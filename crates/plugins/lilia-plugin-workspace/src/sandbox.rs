use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default per-file read limit (256 KiB).
pub const DEFAULT_MAX_READ_BYTES: usize = 256 * 1024;

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Structured errors produced by workspace sandbox, tools, and context operations.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("workspace root `{path}` is invalid: {source}")]
    InvalidRoot {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("path `{path}` escapes workspace root")]
    PathEscape { path: String },
    #[error("invalid path `{path}`: {reason}")]
    InvalidPath { path: String, reason: String },
    #[error("path not found: `{path}`")]
    NotFound { path: String },
    #[error("path `{path}` is not a regular file")]
    NotAFile { path: String },
    #[error("path `{path}` is not a directory")]
    NotADirectory { path: String },
    #[error("approval required for `{tool}`: {reason}")]
    ApprovalRequired { tool: String, reason: String },
    #[error("no workspace root is bound for this task or session")]
    Unbound,
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("workspace I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl WorkspaceError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRoot { .. } => "workspace.invalid_root",
            Self::PathEscape { .. } => "workspace.path_escape",
            Self::InvalidPath { .. } => "workspace.invalid_path",
            Self::NotFound { .. } => "workspace.not_found",
            Self::NotAFile { .. } => "workspace.not_a_file",
            Self::NotADirectory { .. } => "workspace.not_a_directory",
            Self::ApprovalRequired { .. } => "agent.approval_required",
            Self::Unbound => "workspace.unbound",
            Self::InvalidInput(_) => "agent.invalid_input",
            Self::Io(_) => "workspace.io",
        }
    }
}

/// Resolves a task/session-scoped [`WorkspaceSandbox`] on demand.
pub trait WorkspaceResolver: Send + Sync {
    fn resolve_workspace(
        &self,
        session_id: Option<&str>,
    ) -> Result<WorkspaceSandbox, WorkspaceError>;
}

/// Static [`WorkspaceResolver`] bound to a single fixed root directory.
#[derive(Clone, Debug)]
pub struct StaticWorkspaceResolver {
    root: PathBuf,
    max_read_bytes: usize,
}

impl StaticWorkspaceResolver {
    pub fn new(root: impl Into<PathBuf>, max_read_bytes: usize) -> Self {
        Self {
            root: root.into(),
            max_read_bytes,
        }
    }
}

impl WorkspaceResolver for StaticWorkspaceResolver {
    fn resolve_workspace(
        &self,
        _session_id: Option<&str>,
    ) -> Result<WorkspaceSandbox, WorkspaceError> {
        WorkspaceSandbox::with_max_read_bytes(&self.root, self.max_read_bytes)
    }
}

impl<T: WorkspaceResolver + ?Sized> WorkspaceResolver for Arc<T> {
    fn resolve_workspace(
        &self,
        session_id: Option<&str>,
    ) -> Result<WorkspaceSandbox, WorkspaceError> {
        (**self).resolve_workspace(session_id)
    }
}

/// Bounded raw byte read result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedRead {
    pub path: String,
    pub bytes: Vec<u8>,
    pub total_bytes: u64,
    pub truncated: bool,
}

/// Bounded UTF-8 text read result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundedTextRead {
    pub path: String,
    pub content: String,
    pub bytes_read: usize,
    pub total_bytes: u64,
    pub truncated: bool,
}

/// Entry kind within a workspace directory listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceEntryKind {
    File,
    Dir,
    Symlink,
}

/// Deterministic directory entry returned by [`WorkspaceSandbox::list_dir`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub name: String,
    pub path: String,
    pub kind: WorkspaceEntryKind,
    pub size: Option<u64>,
}

/// Result of listing a directory inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceListResult {
    pub path: String,
    pub entries: Vec<WorkspaceEntry>,
    pub truncated: bool,
}

/// Single line match returned by [`WorkspaceSandbox::search_text`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSearchMatch {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub text: String,
}

/// Result of searching text inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSearchResult {
    pub query: String,
    pub path: String,
    pub matches: Vec<WorkspaceSearchMatch>,
    pub truncated: bool,
}

/// Result of an atomic file write inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceWriteResult {
    pub path: String,
    pub bytes_written: usize,
    pub created: bool,
}

/// Filesystem sandbox bound to a canonical workspace root directory.
///
/// Rejects `..` parent traversal, out-of-root absolute paths, and symlink
/// escapes outside the canonical workspace root.
#[derive(Clone, Debug)]
pub struct WorkspaceSandbox {
    canonical_root: PathBuf,
    max_read_bytes: usize,
}

impl WorkspaceSandbox {
    /// Creates a sandbox bound to `root` with [`DEFAULT_MAX_READ_BYTES`].
    pub fn new(root: impl AsRef<Path>) -> Result<Self, WorkspaceError> {
        Self::with_max_read_bytes(root, DEFAULT_MAX_READ_BYTES)
    }

    /// Creates a sandbox bound to `root` with an explicit `max_read_bytes` cap.
    pub fn with_max_read_bytes(
        root: impl AsRef<Path>,
        max_read_bytes: usize,
    ) -> Result<Self, WorkspaceError> {
        if max_read_bytes == 0 {
            return Err(WorkspaceError::InvalidInput(
                "max_read_bytes must be greater than zero".into(),
            ));
        }
        let raw_root = root.as_ref();
        let canonical_root =
            fs::canonicalize(raw_root).map_err(|source| WorkspaceError::InvalidRoot {
                path: raw_root.to_path_buf(),
                source,
            })?;
        if !canonical_root.is_dir() {
            return Err(WorkspaceError::NotADirectory {
                path: raw_root.display().to_string(),
            });
        }
        Ok(Self {
            canonical_root,
            max_read_bytes,
        })
    }

    /// Returns the canonicalized workspace root path.
    pub fn root(&self) -> &Path {
        &self.canonical_root
    }

    /// Returns the default maximum bytes read per file.
    pub fn max_read_bytes(&self) -> usize {
        self.max_read_bytes
    }

    /// Resolves and canonicalizes an existing path inside the workspace root.
    pub fn resolve_existing(&self, path: &str) -> Result<PathBuf, WorkspaceError> {
        let (resolved, exists) = self.resolve_path(path)?;
        if !exists {
            return Err(WorkspaceError::NotFound {
                path: path.to_owned(),
            });
        }
        Ok(resolved)
    }

    /// Resolves a target path for writing inside the workspace root.
    ///
    /// Existing ancestor directories (and existing target symlinks) must resolve
    /// inside the canonical workspace root.
    pub fn resolve_for_write(&self, path: &str) -> Result<PathBuf, WorkspaceError> {
        if path.trim().is_empty() || path == "." {
            return Err(WorkspaceError::InvalidPath {
                path: path.to_owned(),
                reason: "target file path cannot be workspace root".into(),
            });
        }
        let (resolved, _) = self.resolve_path(path)?;
        if resolved == self.canonical_root {
            return Err(WorkspaceError::InvalidPath {
                path: path.to_owned(),
                reason: "target file path cannot be workspace root".into(),
            });
        }
        Ok(resolved)
    }

    /// Converts an in-root resolved path into a normalized workspace-relative string.
    pub fn relative_path(&self, resolved: &Path) -> Result<String, WorkspaceError> {
        let stripped = resolved.strip_prefix(&self.canonical_root).map_err(|_| {
            WorkspaceError::PathEscape {
                path: resolved.display().to_string(),
            }
        })?;
        let parts: Vec<String> = stripped
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            Ok(".".to_owned())
        } else {
            Ok(parts.join("/"))
        }
    }

    /// Reads up to `max_bytes.unwrap_or(self.max_read_bytes)` bytes from a file inside the sandbox.
    pub fn read_bytes_bounded(
        &self,
        path: &str,
        max_bytes: Option<usize>,
    ) -> Result<BoundedRead, WorkspaceError> {
        let limit = match max_bytes {
            Some(0) => {
                return Err(WorkspaceError::InvalidInput(
                    "max_bytes must be greater than zero".into(),
                ));
            }
            Some(requested) => requested.min(self.max_read_bytes),
            None => self.max_read_bytes,
        };
        let resolved = self.resolve_existing(path)?;
        let metadata = fs::metadata(&resolved)?;
        if !metadata.is_file() {
            return Err(WorkspaceError::NotAFile {
                path: path.to_owned(),
            });
        }
        let total_bytes = metadata.len();
        let file = File::open(&resolved)?;
        let mut bytes =
            Vec::with_capacity(limit.min(usize::try_from(total_bytes).unwrap_or(limit)));
        file.take((limit as u64).saturating_add(1))
            .read_to_end(&mut bytes)?;
        let truncated = bytes.len() > limit;
        if truncated {
            bytes.truncate(limit);
        }
        Ok(BoundedRead {
            path: self.relative_path(&resolved)?,
            bytes,
            total_bytes,
            truncated,
        })
    }

    /// Reads up to `max_bytes.unwrap_or(self.max_read_bytes)` bytes as UTF-8 text inside the sandbox.
    pub fn read_text_bounded(
        &self,
        path: &str,
        max_bytes: Option<usize>,
    ) -> Result<BoundedTextRead, WorkspaceError> {
        let mut read = self.read_bytes_bounded(path, max_bytes)?;
        if read.truncated {
            trim_incomplete_utf8_tail(&mut read.bytes);
        }
        let content = String::from_utf8(read.bytes).map_err(|_| {
            WorkspaceError::InvalidInput(format!("file `{}` is not valid UTF-8 text", read.path))
        })?;
        let bytes_read = content.len();
        Ok(BoundedTextRead {
            path: read.path,
            content,
            bytes_read,
            total_bytes: read.total_bytes,
            truncated: read.truncated,
        })
    }

    /// Lists direct children of a directory inside the sandbox in deterministic order.
    pub fn list_dir(
        &self,
        path: &str,
        max_entries: usize,
    ) -> Result<WorkspaceListResult, WorkspaceError> {
        if max_entries == 0 {
            return Err(WorkspaceError::InvalidInput(
                "max_entries must be greater than zero".into(),
            ));
        }
        let target = if path.trim().is_empty() { "." } else { path };
        let resolved = self.resolve_existing(target)?;
        if !resolved.is_dir() {
            return Err(WorkspaceError::NotADirectory {
                path: target.to_owned(),
            });
        }

        let mut entries = Vec::new();
        for dir_entry in fs::read_dir(&resolved)? {
            let dir_entry = dir_entry?;
            let file_type = dir_entry.file_type()?;
            let name = dir_entry.file_name().to_string_lossy().into_owned();
            let entry_path = dir_entry.path();
            let (kind, size, rel_path) = if file_type.is_symlink() {
                match fs::canonicalize(&entry_path) {
                    Ok(target_canon) if is_within_root(&target_canon, &self.canonical_root) => {
                        let meta = fs::metadata(&target_canon)?;
                        let kind = if meta.is_dir() {
                            WorkspaceEntryKind::Dir
                        } else {
                            WorkspaceEntryKind::File
                        };
                        let size = meta.is_file().then_some(meta.len());
                        let rel = join_rel_child(&self.relative_path(&resolved)?, &name);
                        (kind, size, rel)
                    }
                    // Do not leak outside metadata for escaping or dangling symlinks.
                    _ => (
                        WorkspaceEntryKind::Symlink,
                        None,
                        join_rel_child(&self.relative_path(&resolved)?, &name),
                    ),
                }
            } else if file_type.is_dir() {
                (
                    WorkspaceEntryKind::Dir,
                    None,
                    join_rel_child(&self.relative_path(&resolved)?, &name),
                )
            } else {
                let size = dir_entry.metadata().ok().map(|meta| meta.len());
                (
                    WorkspaceEntryKind::File,
                    size,
                    join_rel_child(&self.relative_path(&resolved)?, &name),
                )
            };
            entries.push(WorkspaceEntry {
                name,
                path: rel_path,
                kind,
                size,
            });
        }

        entries.sort_by(|left, right| {
            entry_kind_rank(left.kind)
                .cmp(&entry_kind_rank(right.kind))
                .then_with(|| left.name.cmp(&right.name))
        });

        let truncated = entries.len() > max_entries;
        if truncated {
            entries.truncate(max_entries);
        }

        Ok(WorkspaceListResult {
            path: self.relative_path(&resolved)?,
            entries,
            truncated,
        })
    }

    /// Searches UTF-8 text files inside the sandbox in deterministic order.
    pub fn search_text(
        &self,
        path: Option<&str>,
        query: &str,
        case_sensitive: bool,
        max_matches: usize,
        max_file_bytes: usize,
    ) -> Result<WorkspaceSearchResult, WorkspaceError> {
        if query.is_empty() {
            return Err(WorkspaceError::InvalidInput(
                "search query must not be empty".into(),
            ));
        }
        if max_matches == 0 {
            return Err(WorkspaceError::InvalidInput(
                "max_matches must be greater than zero".into(),
            ));
        }
        let target = path.filter(|value| !value.trim().is_empty()).unwrap_or(".");
        let start = self.resolve_existing(target)?;
        let start_rel = self.relative_path(&start)?;

        let mut files = Vec::new();
        if start.is_file() {
            files.push(start);
        } else if start.is_dir() {
            let mut visited_dirs = std::collections::BTreeSet::new();
            visited_dirs.insert(start.clone());
            self.collect_searchable_files(&start, &mut visited_dirs, &mut files)?;
            files.sort();
        } else {
            return Err(WorkspaceError::InvalidPath {
                path: target.to_owned(),
                reason: "target is neither a file nor a directory".into(),
            });
        }

        let needle = if case_sensitive {
            query.to_owned()
        } else {
            query.to_lowercase()
        };

        let mut matches = Vec::new();
        let mut truncated = false;
        'outer: for file_path in files {
            let Ok(meta) = fs::metadata(&file_path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > max_file_bytes as u64 {
                continue;
            }
            let Ok(bytes) = fs::read(&file_path) else {
                continue;
            };
            if bytes.contains(&0) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let rel_path = self.relative_path(&file_path)?;
            for (line_idx, line_text) in text.lines().enumerate() {
                let col = if case_sensitive {
                    line_text.find(&needle).map(|byte_idx| byte_idx + 1)
                } else {
                    line_text
                        .to_lowercase()
                        .find(&needle)
                        .map(|byte_idx| byte_idx + 1)
                };
                if let Some(column) = col {
                    if matches.len() >= max_matches {
                        truncated = true;
                        break 'outer;
                    }
                    matches.push(WorkspaceSearchMatch {
                        path: rel_path.clone(),
                        line: line_idx + 1,
                        column,
                        text: line_text.to_owned(),
                    });
                }
            }
        }

        Ok(WorkspaceSearchResult {
            query: query.to_owned(),
            path: start_rel,
            matches,
            truncated,
        })
    }

    /// Atomically writes `content` to `path` inside the sandbox.
    pub fn write_atomic(
        &self,
        path: &str,
        content: &[u8],
    ) -> Result<WorkspaceWriteResult, WorkspaceError> {
        let target = self.resolve_for_write(path)?;
        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.is_dir()
        {
            return Err(WorkspaceError::NotAFile {
                path: path.to_owned(),
            });
        }
        let existed = target.exists();
        let parent = target.parent().ok_or_else(|| WorkspaceError::InvalidPath {
            path: path.to_owned(),
            reason: "target path has no parent directory".into(),
        })?;
        fs::create_dir_all(parent)?;

        // Re-verify canonicalized parent after directory creation to defeat symlink races.
        let canon_parent = fs::canonicalize(parent)?;
        if !is_within_root(&canon_parent, &self.canonical_root) {
            return Err(WorkspaceError::PathEscape {
                path: path.to_owned(),
            });
        }
        let file_name = target
            .file_name()
            .ok_or_else(|| WorkspaceError::InvalidPath {
                path: path.to_owned(),
                reason: "target path has no file name".into(),
            })?;
        let canon_target = canon_parent.join(file_name);
        if !is_within_root(&canon_target, &self.canonical_root) {
            return Err(WorkspaceError::PathEscape {
                path: path.to_owned(),
            });
        }

        // Write into a unique temporary sibling file and rename atomically.
        let (tmp_path, mut tmp_file) = create_unique_temp_file(&canon_parent)?;
        let write_result = (|| -> std::io::Result<()> {
            tmp_file.write_all(content)?;
            tmp_file.sync_all()?;
            Ok(())
        })();
        drop(tmp_file);
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(WorkspaceError::Io(err));
        }
        if let Err(err) = fs::rename(&tmp_path, &canon_target) {
            let _ = fs::remove_file(&tmp_path);
            return Err(WorkspaceError::Io(err));
        }

        Ok(WorkspaceWriteResult {
            path: self.relative_path(&canon_target)?,
            bytes_written: content.len(),
            created: !existed,
        })
    }

    fn collect_searchable_files(
        &self,
        dir: &Path,
        visited_dirs: &mut std::collections::BTreeSet<PathBuf>,
        out: &mut Vec<PathBuf>,
    ) -> Result<(), WorkspaceError> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            entries.push(entry?);
        }
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            let file_name = entry.file_name();
            if file_name == ".git" || file_name == "target" {
                continue;
            }
            let entry_path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                let Ok(target_canon) = fs::canonicalize(&entry_path) else {
                    continue;
                };
                if !is_within_root(&target_canon, &self.canonical_root) {
                    continue;
                }
                if target_canon.is_dir() {
                    if visited_dirs.insert(target_canon.clone()) {
                        self.collect_searchable_files(&target_canon, visited_dirs, out)?;
                    }
                } else if target_canon.is_file() {
                    out.push(target_canon);
                }
            } else if file_type.is_dir() {
                let canon_dir = fs::canonicalize(&entry_path)?;
                if is_within_root(&canon_dir, &self.canonical_root)
                    && visited_dirs.insert(canon_dir.clone())
                {
                    self.collect_searchable_files(&canon_dir, visited_dirs, out)?;
                }
            } else if file_type.is_file() {
                out.push(entry_path);
            }
        }
        Ok(())
    }

    fn resolve_path(&self, raw: &str) -> Result<(PathBuf, bool), WorkspaceError> {
        if raw.contains('\0') {
            return Err(WorkspaceError::InvalidPath {
                path: raw.to_owned(),
                reason: "path contains null byte".into(),
            });
        }
        if raw.is_empty() || raw == "." {
            return Ok((self.canonical_root.clone(), true));
        }

        let candidate_path = Path::new(raw);
        let mut has_prefix = false;
        let mut has_root_dir = false;
        let mut relative = PathBuf::new();

        for component in candidate_path.components() {
            match component {
                Component::ParentDir => {
                    return Err(WorkspaceError::PathEscape {
                        path: raw.to_owned(),
                    });
                }
                Component::Prefix(_) => {
                    has_prefix = true;
                }
                Component::RootDir => {
                    has_root_dir = true;
                }
                Component::CurDir => {}
                Component::Normal(part) => {
                    relative.push(part);
                }
            }
        }

        if has_root_dir && !has_prefix && cfg!(windows) {
            return Err(WorkspaceError::PathEscape {
                path: raw.to_owned(),
            });
        }

        let candidate = if candidate_path.is_absolute() || has_prefix || has_root_dir {
            candidate_path.to_path_buf()
        } else if relative.as_os_str().is_empty() {
            return Ok((self.canonical_root.clone(), true));
        } else {
            self.canonical_root.join(&relative)
        };

        let mut probe = candidate;
        let mut missing: Vec<OsString> = Vec::new();
        loop {
            match fs::symlink_metadata(&probe) {
                Ok(meta) => {
                    let canon = if meta.file_type().is_symlink() {
                        fs::canonicalize(&probe).map_err(|_| WorkspaceError::PathEscape {
                            path: raw.to_owned(),
                        })?
                    } else {
                        fs::canonicalize(&probe)?
                    };
                    if !is_within_root(&canon, &self.canonical_root) {
                        return Err(WorkspaceError::PathEscape {
                            path: raw.to_owned(),
                        });
                    }
                    let mut resolved = canon;
                    for part in missing.iter().rev() {
                        resolved.push(part);
                    }
                    if !is_within_root(&resolved, &self.canonical_root) {
                        return Err(WorkspaceError::PathEscape {
                            path: raw.to_owned(),
                        });
                    }
                    return Ok((resolved, missing.is_empty()));
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    let Some(name) = probe.file_name().map(std::ffi::OsStr::to_os_string) else {
                        return Err(WorkspaceError::PathEscape {
                            path: raw.to_owned(),
                        });
                    };
                    missing.push(name);
                    if !probe.pop() {
                        return Err(WorkspaceError::PathEscape {
                            path: raw.to_owned(),
                        });
                    }
                }
                Err(err) => return Err(WorkspaceError::Io(err)),
            }
        }
    }
}

fn is_within_root(path: &Path, canonical_root: &Path) -> bool {
    path == canonical_root || path.starts_with(canonical_root)
}

fn entry_kind_rank(kind: WorkspaceEntryKind) -> u8 {
    match kind {
        WorkspaceEntryKind::Dir => 0,
        WorkspaceEntryKind::File => 1,
        WorkspaceEntryKind::Symlink => 2,
    }
}

fn join_rel_child(parent_rel: &str, name: &str) -> String {
    if parent_rel == "." || parent_rel.is_empty() {
        name.to_owned()
    } else {
        format!("{parent_rel}/{name}")
    }
}

fn trim_incomplete_utf8_tail(bytes: &mut Vec<u8>) {
    // At most 3 trailing bytes can belong to a multi-byte UTF-8 codepoint cut at `max_bytes`.
    let trim_limit = bytes.len().saturating_sub(3);
    while bytes.len() > trim_limit {
        if std::str::from_utf8(bytes).is_ok() {
            break;
        }
        bytes.pop();
    }
}

fn create_unique_temp_file(dir: &Path) -> std::io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".lilia-tmp-{pid}-{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "failed to allocate unique temporary file",
    ))
}
