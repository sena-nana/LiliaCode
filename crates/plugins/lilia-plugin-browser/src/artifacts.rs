use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use lilia_contracts::{BrowserPage, is_opaque_browser_resource_ref};
use sha2::{Digest, Sha256};

use crate::backend::BrowserError;

const SCREENSHOTS_SUBDIR: &str = "screenshots";
const RESOURCE_PREFIX: &str = "resource://browser/screenshots/";
/// Default maximum number of cached browser screenshot PNGs retained on disk.
pub const DEFAULT_MAX_SCREENSHOT_COUNT: usize = 200;
/// Default maximum total size of cached browser screenshot PNGs retained on disk (128 MiB).
pub const DEFAULT_MAX_SCREENSHOT_BYTES: u64 = 128 * 1024 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// User-space store materializing browser screenshots under `$LILIA_HOME/artifacts/browser/screenshots/<sha256>.png`
/// with bounded LRU eviction and issuing opaque `resource://browser/...` references across the Product/Agent boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserArtifactStore {
    artifacts_root: PathBuf,
    max_screenshots: usize,
    max_total_bytes: u64,
}

impl BrowserArtifactStore {
    /// Creates an artifact store rooted at `artifacts_root` (typically `$LILIA_HOME/artifacts/browser`).
    pub fn new(artifacts_root: impl Into<PathBuf>) -> Self {
        Self {
            artifacts_root: artifacts_root.into(),
            max_screenshots: DEFAULT_MAX_SCREENSHOT_COUNT,
            max_total_bytes: DEFAULT_MAX_SCREENSHOT_BYTES,
        }
    }

    pub fn with_max_screenshots(mut self, max_screenshots: usize) -> Self {
        self.max_screenshots = max_screenshots.max(1);
        self
    }

    pub fn with_max_total_bytes(mut self, max_total_bytes: u64) -> Self {
        self.max_total_bytes = max_total_bytes.max(1);
        self
    }

    pub fn max_screenshots(&self) -> usize {
        self.max_screenshots
    }

    pub fn max_total_bytes(&self) -> u64 {
        self.max_total_bytes
    }

    pub fn artifacts_root(&self) -> &Path {
        &self.artifacts_root
    }

    pub fn screenshots_dir(&self) -> PathBuf {
        self.artifacts_root.join(SCREENSHOTS_SUBDIR)
    }

    /// Persists PNG screenshot bytes via standard user-space `std::fs` and returns an opaque
    /// `resource://browser/screenshots/<sha256>.png` handle.
    pub fn store_screenshot(&self, png_bytes: &[u8]) -> Result<String, BrowserError> {
        if png_bytes.is_empty() {
            return Err(BrowserError::InvalidInput(
                "screenshot bytes must not be empty".to_owned(),
            ));
        }

        let sha256 = sha256_hex(png_bytes);
        let opaque_ref = format!("{RESOURCE_PREFIX}{sha256}.png");
        if !is_opaque_browser_resource_ref(&opaque_ref) {
            return Err(BrowserError::InvalidResourceRef(opaque_ref));
        }

        let screenshots_dir = self.screenshots_dir();
        fs::create_dir_all(&screenshots_dir)?;

        let target_path = screenshots_dir.join(format!("{sha256}.png"));
        if target_path.exists() {
            touch_mtime(&target_path);
        } else {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let temp_path = screenshots_dir.join(format!(".tmp-{}-{seq}.png", std::process::id()));
            fs::write(&temp_path, png_bytes)?;
            if let Err(err) = fs::rename(&temp_path, &target_path) {
                let _ = fs::remove_file(&temp_path);
                if !target_path.exists() {
                    return Err(BrowserError::Io(err));
                }
            }
            touch_mtime(&target_path);
        }

        self.evict_lru_if_needed(&screenshots_dir, &target_path);
        Ok(opaque_ref)
    }

    fn evict_lru_if_needed(&self, screenshots_dir: &Path, keep_path: &Path) {
        let Ok(read_dir) = fs::read_dir(screenshots_dir) else {
            return;
        };
        let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total_bytes = 0u64;
        for entry in read_dir.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with(".tmp-") || !name.ends_with(".png") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let size = meta.len();
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total_bytes = total_bytes.saturating_add(size);
            entries.push((path, size, mtime));
        }
        let mut count = entries.len();
        if count <= self.max_screenshots && total_bytes <= self.max_total_bytes {
            return;
        }
        entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
        for (path, size, _) in entries {
            if count <= self.max_screenshots && total_bytes <= self.max_total_bytes {
                break;
            }
            if path == keep_path {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                count = count.saturating_sub(1);
                total_bytes = total_bytes.saturating_sub(size);
            }
        }
    }

    /// Materializes `page.screenshot_bytes` into an opaque `page.screenshot_artifact` reference and
    /// always strips `page.screenshot_bytes = None` before exposing wire `BrowserPage`.
    pub fn materialize_page(&self, page: &mut BrowserPage) -> Result<Option<String>, BrowserError> {
        if let Some(existing) = &page.screenshot_artifact
            && !is_opaque_browser_resource_ref(existing)
        {
            return Err(BrowserError::InvalidResourceRef(existing.clone()));
        }

        if let Some(bytes) = page.screenshot_bytes.take() {
            let opaque_ref = self.store_screenshot(&bytes)?;
            page.screenshot_artifact = Some(opaque_ref);
        }

        Ok(page.screenshot_artifact.clone())
    }

    /// Resolves an opaque `resource://browser/screenshots/<sha256>.png` reference back to its
    /// local file path for host-only presentation.
    pub fn resolve_screenshot_path(&self, opaque_ref: &str) -> Result<PathBuf, BrowserError> {
        if !is_opaque_browser_resource_ref(opaque_ref) {
            return Err(BrowserError::InvalidResourceRef(opaque_ref.to_owned()));
        }
        let Some(filename) = opaque_ref.strip_prefix(RESOURCE_PREFIX) else {
            return Err(BrowserError::InvalidResourceRef(opaque_ref.to_owned()));
        };
        let Some(stem) = filename.strip_suffix(".png") else {
            return Err(BrowserError::InvalidResourceRef(opaque_ref.to_owned()));
        };
        if stem.len() != 64 || !stem.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(BrowserError::InvalidResourceRef(opaque_ref.to_owned()));
        }
        Ok(self.screenshots_dir().join(filename))
    }
}

fn touch_mtime(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
