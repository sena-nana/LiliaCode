use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lilia_contracts::{BrowserPage, is_opaque_browser_resource_ref};
use sha2::{Digest, Sha256};

use crate::backend::BrowserError;

const SCREENSHOTS_SUBDIR: &str = "screenshots";
const RESOURCE_PREFIX: &str = "resource://browser/screenshots/";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// User-space store materializing browser screenshots under `$LILIA_HOME/artifacts/browser/screenshots/<sha256>.png`
/// and issuing opaque `resource://browser/...` references across the Product/Agent boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserArtifactStore {
    artifacts_root: PathBuf,
}

impl BrowserArtifactStore {
    /// Creates an artifact store rooted at `artifacts_root` (typically `$LILIA_HOME/artifacts/browser`).
    pub fn new(artifacts_root: impl Into<PathBuf>) -> Self {
        Self {
            artifacts_root: artifacts_root.into(),
        }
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
        if !target_path.exists() {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let temp_path = screenshots_dir.join(format!(".tmp-{}-{seq}.png", std::process::id()));
            fs::write(&temp_path, png_bytes)?;
            if let Err(err) = fs::rename(&temp_path, &target_path) {
                let _ = fs::remove_file(&temp_path);
                if !target_path.exists() {
                    return Err(BrowserError::Io(err));
                }
            }
        }

        Ok(opaque_ref)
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

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
