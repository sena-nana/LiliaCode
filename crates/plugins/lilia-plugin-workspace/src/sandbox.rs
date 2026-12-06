use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default per-file read limit (256 KiB).
pub const DEFAULT_MAX_READ_BYTES: usize = 256 * 1024;
const DEFAULT_IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".venv",
    "__pycache__",
];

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

/// Bounded UTF-8 line-range read result supporting pagination past [`DEFAULT_MAX_READ_BYTES`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundedLineRangeRead {
    pub path: String,
    pub content: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(default)]
    pub total_lines: usize,
    pub lines_read: usize,
    pub bytes_read: usize,
    pub total_bytes: u64,
    pub truncated: bool,
    pub has_more: bool,
}

/// Structured result returned by [`WorkspaceSandbox::read_file_structured`] for `workspace.read_file`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFileReadResult {
    pub path: String,
    pub content: String,
    pub is_binary: bool,
    pub file_kind: String,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub lines_read: usize,
    pub bytes_read: usize,
    pub total_bytes: u64,
    pub truncated: bool,
    pub has_more: bool,
}

/// Result of matching workspace file paths against a glob pattern.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGlobResult {
    pub pattern: String,
    pub path: String,
    pub matches: Vec<String>,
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

/// Context line attached to a [`WorkspaceSearchMatch`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSearchContextLine {
    pub line: usize,
    pub text: String,
}

/// File skipped during [`WorkspaceSandbox::search_text`] (for example, exceeding size limit).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSkippedFile {
    pub path: String,
    pub size_bytes: u64,
    pub reason: String,
}

/// Single line match returned by [`WorkspaceSandbox::search_text`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSearchMatch {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before_context: Vec<WorkspaceSearchContextLine>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_context: Vec<WorkspaceSearchContextLine>,
}

/// Result of searching text inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSearchResult {
    pub query: String,
    pub path: String,
    pub matches: Vec<WorkspaceSearchMatch>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_files: Vec<WorkspaceSkippedFile>,
}

/// Options for [`WorkspaceSandbox::search_text_detailed`].
#[derive(Clone, Debug)]
pub struct WorkspaceSearchOptions<'a> {
    pub path: Option<&'a str>,
    pub query: &'a str,
    pub case_sensitive: bool,
    pub use_regex: bool,
    pub max_matches: usize,
    pub max_file_bytes: usize,
    pub context_lines: usize,
    pub file_glob: Option<&'a str>,
}

/// Result of an atomic file write inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceWriteResult {
    pub path: String,
    pub bytes_written: usize,
    pub created: bool,
}

/// Result of a targeted file edit inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEditResult {
    pub path: String,
    pub replacements: usize,
    pub bytes_written: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
}

/// Result of deleting a file inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDeleteResult {
    pub path: String,
    pub deleted: bool,
}

/// Result of renaming or moving a path inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRenameResult {
    pub from: String,
    pub to: String,
}

/// Result of creating a directory inside [`WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCreateDirResult {
    pub path: String,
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

    /// Reads a 1-based inclusive line range (`start_line..=end_line`) from a UTF-8 text file
    /// line-by-line, bounded to `max_bytes.unwrap_or(self.max_read_bytes)` bytes so files larger
    /// than `max_read_bytes` can be paginated cleanly past the head.
    pub fn read_text_lines_bounded(
        &self,
        path: &str,
        start_line: usize,
        end_line: Option<usize>,
        max_bytes: Option<usize>,
    ) -> Result<BoundedLineRangeRead, WorkspaceError> {
        if start_line == 0 {
            return Err(WorkspaceError::InvalidInput(
                "start_line must be at least 1".into(),
            ));
        }
        if let Some(end) = end_line
            && end < start_line
        {
            return Err(WorkspaceError::InvalidInput(
                "end_line must be greater than or equal to start_line".into(),
            ));
        }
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
        let rel_path = self.relative_path(&resolved)?;
        let total_bytes = metadata.len();
        let mut reader = BufReader::new(File::open(&resolved)?);
        let mut raw_line = Vec::new();
        let mut content = String::new();
        let mut current_line: usize = 0;
        let mut actual_end_line: usize = 0;
        let mut lines_read: usize = 0;
        let mut truncated = false;
        let mut has_more = false;

        loop {
            raw_line.clear();
            let read_n = reader.read_until(b'\n', &mut raw_line)?;
            if read_n == 0 {
                break;
            }
            current_line += 1;
            if current_line < start_line {
                continue;
            }
            if let Some(end) = end_line
                && current_line > end
            {
                has_more = true;
                break;
            }
            if raw_line.contains(&0) {
                return Err(WorkspaceError::InvalidInput(format!(
                    "file `{rel_path}` appears to be binary (contains NUL byte)"
                )));
            }
            let line_str = std::str::from_utf8(&raw_line).map_err(|_| {
                WorkspaceError::InvalidInput(format!("file `{rel_path}` is not valid UTF-8 text"))
            })?;
            if content.len() + line_str.len() > limit {
                if lines_read == 0 {
                    let mut slice_len = limit.min(line_str.len());
                    while slice_len > 0 && !line_str.is_char_boundary(slice_len) {
                        slice_len -= 1;
                    }
                    content.push_str(&line_str[..slice_len]);
                    lines_read = 1;
                    actual_end_line = current_line;
                }
                truncated = true;
                has_more = true;
                break;
            }
            content.push_str(line_str);
            lines_read += 1;
            actual_end_line = current_line;
        }

        // Continue counting remaining lines for accurate `total_lines` metadata.
        let mut total_lines = current_line;
        if has_more || truncated {
            loop {
                raw_line.clear();
                let read_n = reader.read_until(b'\n', &mut raw_line)?;
                if read_n == 0 {
                    break;
                }
                total_lines += 1;
            }
        }

        let bytes_read = content.len();
        Ok(BoundedLineRangeRead {
            path: rel_path,
            content,
            start_line,
            end_line: actual_end_line,
            total_lines,
            lines_read,
            bytes_read,
            total_bytes,
            truncated,
            has_more,
        })
    }

    /// Reads a file inside the sandbox for `workspace.read_file`, returning line-numbered text
    /// (unless `line_numbers == false`), full `total_lines`/`start_line`/`end_line` metadata,
    /// and clean metadata for binary, image, and PDF files.
    pub fn read_file_structured(
        &self,
        path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        max_bytes: Option<usize>,
        line_numbers: bool,
    ) -> Result<WorkspaceFileReadResult, WorkspaceError> {
        let resolved = self.resolve_existing(path)?;
        let metadata = fs::metadata(&resolved)?;
        if !metadata.is_file() {
            return Err(WorkspaceError::NotAFile {
                path: path.to_owned(),
            });
        }
        let rel_path = self.relative_path(&resolved)?;
        let total_bytes = metadata.len();

        let mut sample = Vec::with_capacity(8192.min(usize::try_from(total_bytes).unwrap_or(8192)));
        File::open(&resolved)?.take(8192).read_to_end(&mut sample)?;
        if let Some((kind, mime)) = detect_binary_file_kind(&resolved, &sample) {
            return Ok(binary_read_result(rel_path, kind, mime, total_bytes));
        }

        if start_line.is_some() || end_line.is_some() {
            let eff_start = start_line.unwrap_or(1);
            match self.read_text_lines_bounded(path, eff_start, end_line, max_bytes) {
                Ok(read) => {
                    let display_content = if line_numbers {
                        format_numbered_lines(&read.content, read.start_line)
                    } else {
                        read.content
                    };
                    return Ok(WorkspaceFileReadResult {
                        path: read.path,
                        content: display_content,
                        is_binary: false,
                        file_kind: "text".to_owned(),
                        mime_type: "text/plain".to_owned(),
                        message: None,
                        total_lines: read.total_lines,
                        start_line: if read.lines_read == 0 {
                            0
                        } else {
                            read.start_line
                        },
                        end_line: read.end_line,
                        lines_read: read.lines_read,
                        bytes_read: read.bytes_read,
                        total_bytes: read.total_bytes,
                        truncated: read.truncated,
                        has_more: read.has_more,
                    });
                }
                Err(WorkspaceError::InvalidInput(msg))
                    if msg.contains("not valid UTF-8 text") || msg.contains("NUL byte") =>
                {
                    return Ok(binary_read_result(
                        rel_path,
                        "binary",
                        "application/octet-stream",
                        total_bytes,
                    ));
                }
                Err(err) => return Err(err),
            }
        }

        let mut raw = self.read_bytes_bounded(path, max_bytes)?;
        if raw.truncated {
            trim_incomplete_utf8_tail(&mut raw.bytes);
        }
        if raw.bytes.contains(&0) {
            return Ok(binary_read_result(
                rel_path,
                "binary",
                "application/octet-stream",
                total_bytes,
            ));
        }
        let Ok(text) = String::from_utf8(raw.bytes) else {
            return Ok(binary_read_result(
                rel_path,
                "binary",
                "application/octet-stream",
                total_bytes,
            ));
        };
        let total_lines = count_file_lines(&resolved)?;
        let bytes_read = text.len();
        let lines_read = text.lines().count();
        let (eff_start, eff_end) = if lines_read == 0 {
            (0, 0)
        } else {
            (1, lines_read)
        };
        let has_more = raw.truncated || eff_end < total_lines;
        let display_content = if line_numbers && lines_read > 0 {
            format_numbered_lines(&text, 1)
        } else {
            text
        };

        Ok(WorkspaceFileReadResult {
            path: rel_path,
            content: display_content,
            is_binary: false,
            file_kind: "text".to_owned(),
            mime_type: "text/plain".to_owned(),
            message: None,
            total_lines,
            start_line: eff_start,
            end_line: eff_end,
            lines_read,
            bytes_read,
            total_bytes: raw.total_bytes,
            truncated: raw.truncated,
            has_more,
        })
    }

    /// Matches workspace file paths inside the sandbox against a glob pattern in deterministic order.
    pub fn glob(
        &self,
        path: Option<&str>,
        pattern: &str,
        max_results: usize,
    ) -> Result<WorkspaceGlobResult, WorkspaceError> {
        let trimmed_pattern = pattern.trim();
        if trimmed_pattern.is_empty() || trimmed_pattern.contains('\0') {
            return Err(WorkspaceError::InvalidInput(
                "glob pattern must not be empty or contain null bytes".into(),
            ));
        }
        let normalized_pattern = trimmed_pattern
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_owned();
        if normalized_pattern.split('/').any(|seg| seg == "..") {
            return Err(WorkspaceError::PathEscape {
                path: pattern.to_owned(),
            });
        }
        if max_results == 0 {
            return Err(WorkspaceError::InvalidInput(
                "max_results must be greater than zero".into(),
            ));
        }
        let regex = compile_glob_regex(&normalized_pattern)?;
        let target = path.filter(|value| !value.trim().is_empty()).unwrap_or(".");
        let start = self.resolve_existing(target)?;
        let start_rel = self.relative_path(&start)?;
        let allowed_ignored_dir = normalized_pattern
            .split('/')
            .next()
            .filter(|seg| !seg.contains('*') && !seg.contains('?') && !seg.contains('['));

        let mut files = Vec::new();
        if start.is_file() {
            files.push(start.clone());
        } else if start.is_dir() {
            let mut visited_dirs = std::collections::BTreeSet::new();
            visited_dirs.insert(start.clone());
            let mut ignore_rules = self.load_ancestor_gitignore_rules(&start);
            self.collect_searchable_files(
                &start,
                &mut visited_dirs,
                &mut ignore_rules,
                allowed_ignored_dir,
                &mut files,
            )?;
            files.sort();
        } else {
            return Err(WorkspaceError::InvalidPath {
                path: target.to_owned(),
                reason: "target is neither a file nor a directory".into(),
            });
        }

        let mut matches = Vec::new();
        let mut truncated = false;
        let match_against_start = start_rel != ".";
        for file_path in files {
            let rel_path = self.relative_path(&file_path)?;
            let candidate = if match_against_start {
                rel_path
                    .strip_prefix(&format!("{start_rel}/"))
                    .unwrap_or(&rel_path)
            } else {
                rel_path.as_str()
            };
            if regex.is_match(candidate) {
                if matches.len() >= max_results {
                    truncated = true;
                    break;
                }
                matches.push(rel_path);
            }
        }

        Ok(WorkspaceGlobResult {
            pattern: pattern.to_owned(),
            path: start_rel,
            matches,
            truncated,
        })
    }

    /// Collects all non-gitignored, non-default-ignored regular files inside the workspace sandbox
    /// in deterministic lexicographical order.
    pub fn collect_workspace_files(&self) -> Result<Vec<PathBuf>, WorkspaceError> {
        let mut visited_dirs = std::collections::BTreeSet::new();
        visited_dirs.insert(self.canonical_root.clone());
        let mut ignore_rules = self.load_ancestor_gitignore_rules(&self.canonical_root);
        let mut files = Vec::new();
        self.collect_searchable_files(
            &self.canonical_root,
            &mut visited_dirs,
            &mut ignore_rules,
            None,
            &mut files,
        )?;
        files.sort();
        Ok(files)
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
        self.search_text_with_options(
            path,
            query,
            case_sensitive,
            false,
            max_matches,
            max_file_bytes,
        )
    }

    /// Searches UTF-8 text files inside the sandbox with optional regular-expression matching.
    pub fn search_text_with_options(
        &self,
        path: Option<&str>,
        query: &str,
        case_sensitive: bool,
        use_regex: bool,
        max_matches: usize,
        max_file_bytes: usize,
    ) -> Result<WorkspaceSearchResult, WorkspaceError> {
        self.search_text_detailed(WorkspaceSearchOptions {
            path,
            query,
            case_sensitive,
            use_regex,
            max_matches,
            max_file_bytes,
            context_lines: 0,
            file_glob: None,
        })
    }

    /// Searches UTF-8 text files inside the sandbox with context lines, file glob filtering,
    /// and skipped-file reporting for oversized files.
    pub fn search_text_detailed(
        &self,
        opts: WorkspaceSearchOptions<'_>,
    ) -> Result<WorkspaceSearchResult, WorkspaceError> {
        let WorkspaceSearchOptions {
            path,
            query,
            case_sensitive,
            use_regex,
            max_matches,
            max_file_bytes,
            context_lines,
            file_glob,
        } = opts;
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
        let compiled_regex = if use_regex {
            Some(SimpleRegex::compile(query, case_sensitive)?)
        } else {
            None
        };
        let compiled_file_glob = match file_glob.map(str::trim).filter(|g| !g.is_empty()) {
            Some(raw_glob) => {
                if raw_glob.contains('\0') {
                    return Err(WorkspaceError::InvalidInput(
                        "file_glob must not contain null bytes".into(),
                    ));
                }
                let normalized = raw_glob
                    .replace('\\', "/")
                    .trim_start_matches("./")
                    .to_owned();
                if normalized.split('/').any(|seg| seg == "..") {
                    return Err(WorkspaceError::PathEscape {
                        path: raw_glob.to_owned(),
                    });
                }
                let has_slash = normalized.contains('/');
                let regex = compile_glob_regex(&normalized)?;
                Some((regex, has_slash))
            }
            None => None,
        };

        let target = path.filter(|value| !value.trim().is_empty()).unwrap_or(".");
        let start = self.resolve_existing(target)?;
        let start_rel = self.relative_path(&start)?;

        let mut files = Vec::new();
        if start.is_file() {
            files.push(start);
        } else if start.is_dir() {
            let mut visited_dirs = std::collections::BTreeSet::new();
            visited_dirs.insert(start.clone());
            let mut ignore_rules = self.load_ancestor_gitignore_rules(&start);
            self.collect_searchable_files(
                &start,
                &mut visited_dirs,
                &mut ignore_rules,
                None,
                &mut files,
            )?;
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
        let mut skipped_files = Vec::new();
        let mut truncated = false;
        let match_against_start = start_rel != ".";
        'outer: for file_path in files {
            let rel_path = self.relative_path(&file_path)?;
            if let Some((ref glob_re, has_slash)) = compiled_file_glob {
                let candidate = if match_against_start {
                    rel_path
                        .strip_prefix(&format!("{start_rel}/"))
                        .unwrap_or(&rel_path)
                } else {
                    rel_path.as_str()
                };
                let matched = if has_slash {
                    glob_re.is_match(candidate) || glob_re.is_match(&rel_path)
                } else {
                    let file_name = file_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(candidate);
                    glob_re.is_match(file_name) || glob_re.is_match(candidate)
                };
                if !matched {
                    continue;
                }
            }
            let Ok(meta) = fs::metadata(&file_path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if meta.len() > max_file_bytes as u64 {
                if skipped_files.len() < 100 {
                    skipped_files.push(WorkspaceSkippedFile {
                        path: rel_path,
                        size_bytes: meta.len(),
                        reason: format!("exceeds max_search_file_bytes ({max_file_bytes} bytes)"),
                    });
                }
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
            let lines: Vec<&str> = text.lines().collect();
            for (line_idx, line_text) in lines.iter().enumerate() {
                let col = if let Some(re) = &compiled_regex {
                    re.find_byte_start(line_text).map(|byte_idx| byte_idx + 1)
                } else if case_sensitive {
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
                    let before_context = if context_lines > 0 {
                        let start_ctx = line_idx.saturating_sub(context_lines);
                        (start_ctx..line_idx)
                            .map(|i| WorkspaceSearchContextLine {
                                line: i + 1,
                                text: lines[i].to_owned(),
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let after_context = if context_lines > 0 {
                        let end_ctx = (line_idx + 1 + context_lines).min(lines.len());
                        ((line_idx + 1)..end_ctx)
                            .map(|i| WorkspaceSearchContextLine {
                                line: i + 1,
                                text: lines[i].to_owned(),
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    matches.push(WorkspaceSearchMatch {
                        path: rel_path.clone(),
                        line: line_idx + 1,
                        column,
                        text: (*line_text).to_owned(),
                        before_context,
                        after_context,
                    });
                }
            }
        }

        Ok(WorkspaceSearchResult {
            query: query.to_owned(),
            path: start_rel,
            matches,
            truncated,
            skipped_files,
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

    /// Atomically edits an existing UTF-8 text file via targeted string replacement with optional
    /// 1-based inclusive line validation (`start_line..=end_line`).
    pub fn edit_file(
        &self,
        path: &str,
        old_text: &str,
        new_text: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        replace_all: bool,
    ) -> Result<WorkspaceEditResult, WorkspaceError> {
        if old_text.is_empty() {
            return Err(WorkspaceError::InvalidInput(
                "old_text must not be empty".into(),
            ));
        }
        if let Some(start) = start_line
            && start == 0
        {
            return Err(WorkspaceError::InvalidInput(
                "start_line must be at least 1".into(),
            ));
        }
        if let Some(end) = end_line
            && end == 0
        {
            return Err(WorkspaceError::InvalidInput(
                "end_line must be at least 1".into(),
            ));
        }
        if let (Some(start), Some(end)) = (start_line, end_line)
            && end < start
        {
            return Err(WorkspaceError::InvalidInput(
                "end_line must be greater than or equal to start_line".into(),
            ));
        }

        let resolved = self.resolve_existing(path)?;
        let metadata = fs::metadata(&resolved)?;
        if !metadata.is_file() {
            return Err(WorkspaceError::NotAFile {
                path: path.to_owned(),
            });
        }
        let rel_path = self.relative_path(&resolved)?;
        let max_edit_bytes = self.max_read_bytes.max(4 * 1024 * 1024);
        if metadata.len() > max_edit_bytes as u64 {
            return Err(WorkspaceError::InvalidInput(format!(
                "file `{rel_path}` exceeds maximum editable size ({max_edit_bytes} bytes)"
            )));
        }
        let raw = fs::read(&resolved)?;
        if raw.contains(&0) {
            return Err(WorkspaceError::InvalidInput(format!(
                "file `{rel_path}` is binary and cannot be text-edited"
            )));
        }
        let content = String::from_utf8(raw).map_err(|_| {
            WorkspaceError::InvalidInput(format!("file `{rel_path}` is not valid UTF-8 text"))
        })?;

        let line_spans = compute_line_byte_spans(&content);
        let total_lines = line_spans.len();
        let (range_start_byte, range_end_byte) = if start_line.is_some() || end_line.is_some() {
            if total_lines == 0 {
                return Err(WorkspaceError::InvalidInput(format!(
                    "file `{rel_path}` is empty; line range is out of bounds"
                )));
            }
            let eff_start = start_line.unwrap_or(1);
            let eff_end = end_line.unwrap_or(total_lines);
            if eff_start > total_lines || eff_end > total_lines {
                return Err(WorkspaceError::InvalidInput(format!(
                    "line range {eff_start}..={eff_end} exceeds total lines ({total_lines}) in `{rel_path}`"
                )));
            }
            (line_spans[eff_start - 1].0, line_spans[eff_end - 1].1)
        } else {
            (0, content.len())
        };

        let target_slice = &content[range_start_byte..range_end_byte];
        let match_offsets: Vec<usize> = target_slice
            .match_indices(old_text)
            .map(|(idx, _)| range_start_byte + idx)
            .collect();

        if match_offsets.is_empty() {
            return Err(WorkspaceError::InvalidInput(format!(
                "old_text not found in `{rel_path}`{}",
                if start_line.is_some() || end_line.is_some() {
                    " within specified line range"
                } else {
                    ""
                }
            )));
        }
        if match_offsets.len() > 1 && !replace_all {
            return Err(WorkspaceError::InvalidInput(format!(
                "old_text matched {} locations in `{rel_path}`; provide more context, specify start_line/end_line, or set replace_all=true",
                match_offsets.len()
            )));
        }

        let updated = if replace_all {
            let replaced_slice = target_slice.replace(old_text, new_text);
            let mut out =
                String::with_capacity(content.len() - target_slice.len() + replaced_slice.len());
            out.push_str(&content[..range_start_byte]);
            out.push_str(&replaced_slice);
            out.push_str(&content[range_end_byte..]);
            out
        } else {
            let pos = match_offsets[0];
            let mut out = String::with_capacity(content.len() - old_text.len() + new_text.len());
            out.push_str(&content[..pos]);
            out.push_str(new_text);
            out.push_str(&content[pos + old_text.len()..]);
            out
        };

        let written = self.write_atomic(&rel_path, updated.as_bytes())?;
        Ok(WorkspaceEditResult {
            path: written.path,
            replacements: if replace_all { match_offsets.len() } else { 1 },
            bytes_written: written.bytes_written,
            start_line,
            end_line,
        })
    }

    /// Deletes a regular file strictly inside the sandbox jail.
    pub fn delete_file(&self, rel_path: &str) -> Result<WorkspaceDeleteResult, WorkspaceError> {
        let entry = self.resolve_existing_non_root_entry(rel_path)?;
        let meta = fs::symlink_metadata(&entry)?;
        if meta.file_type().is_symlink() {
            let target_canon =
                fs::canonicalize(&entry).map_err(|_| WorkspaceError::PathEscape {
                    path: rel_path.to_owned(),
                })?;
            if !is_within_root(&target_canon, &self.canonical_root) {
                return Err(WorkspaceError::PathEscape {
                    path: rel_path.to_owned(),
                });
            }
            return Err(WorkspaceError::NotAFile {
                path: rel_path.to_owned(),
            });
        }
        if !meta.is_file() {
            return Err(WorkspaceError::NotAFile {
                path: rel_path.to_owned(),
            });
        }
        let canon = fs::canonicalize(&entry)?;
        if !is_within_root(&canon, &self.canonical_root) || canon == self.canonical_root {
            return Err(WorkspaceError::PathEscape {
                path: rel_path.to_owned(),
            });
        }
        let relative = self.relative_path(&canon)?;
        fs::remove_file(&canon)?;
        Ok(WorkspaceDeleteResult {
            path: relative,
            deleted: true,
        })
    }

    /// Creates a directory (and any missing parent directories) strictly inside the sandbox jail.
    pub fn create_dir(&self, rel_path: &str) -> Result<PathBuf, WorkspaceError> {
        let target = self.resolve_for_write(rel_path)?;
        if let Ok(meta) = fs::symlink_metadata(&target) {
            let is_dir = if meta.file_type().is_symlink() {
                fs::metadata(&target).is_ok_and(|m| m.is_dir())
            } else {
                meta.is_dir()
            };
            if !is_dir {
                return Err(WorkspaceError::NotADirectory {
                    path: rel_path.to_owned(),
                });
            }
        }
        fs::create_dir_all(&target)?;
        let canon = fs::canonicalize(&target)?;
        if !is_within_root(&canon, &self.canonical_root) {
            return Err(WorkspaceError::PathEscape {
                path: rel_path.to_owned(),
            });
        }
        Ok(canon)
    }

    /// Renames or moves a file or directory strictly inside the sandbox jail.
    ///
    /// Validates both source and destination against parent traversal, workspace root overwrite,
    /// directory self-nesting, and symlink escapes.
    pub fn rename_path(&self, from_rel: &str, to_rel: &str) -> Result<PathBuf, WorkspaceError> {
        let from = self.resolve_existing_non_root_entry(from_rel)?;
        let to = self.resolve_for_write(to_rel)?;

        let from_canon = fs::canonicalize(&from)?;
        if from_canon == self.canonical_root || !is_within_root(&from_canon, &self.canonical_root) {
            return Err(WorkspaceError::InvalidPath {
                path: from_rel.to_owned(),
                reason: "source path cannot be workspace root".into(),
            });
        }
        if from_canon.is_dir() && to.starts_with(&from_canon) && to != from_canon {
            return Err(WorkspaceError::InvalidPath {
                path: to_rel.to_owned(),
                reason: "cannot move a directory inside itself".into(),
            });
        }

        let to_parent = to.parent().ok_or_else(|| WorkspaceError::InvalidPath {
            path: to_rel.to_owned(),
            reason: "destination path has no parent directory".into(),
        })?;
        fs::create_dir_all(to_parent)?;
        let canon_to_parent = fs::canonicalize(to_parent)?;
        if !is_within_root(&canon_to_parent, &self.canonical_root) {
            return Err(WorkspaceError::PathEscape {
                path: to_rel.to_owned(),
            });
        }
        let to_file_name = to.file_name().ok_or_else(|| WorkspaceError::InvalidPath {
            path: to_rel.to_owned(),
            reason: "destination path has no file name".into(),
        })?;
        let canon_to = canon_to_parent.join(to_file_name);
        if canon_to == self.canonical_root {
            return Err(WorkspaceError::InvalidPath {
                path: to_rel.to_owned(),
                reason: "destination path cannot be workspace root".into(),
            });
        }
        if !is_within_root(&canon_to, &self.canonical_root) {
            return Err(WorkspaceError::PathEscape {
                path: to_rel.to_owned(),
            });
        }
        if let Ok(meta) = fs::symlink_metadata(&canon_to)
            && meta.file_type().is_symlink()
        {
            let target_canon =
                fs::canonicalize(&canon_to).map_err(|_| WorkspaceError::PathEscape {
                    path: to_rel.to_owned(),
                })?;
            if !is_within_root(&target_canon, &self.canonical_root) {
                return Err(WorkspaceError::PathEscape {
                    path: to_rel.to_owned(),
                });
            }
        }

        fs::rename(&from, &canon_to)?;
        Ok(fs::canonicalize(&canon_to).unwrap_or(canon_to))
    }

    /// Deletes a directory strictly inside the sandbox jail.
    ///
    /// Refuses deleting the workspace root (`.`) and refuses deleting through symlinks.
    pub fn delete_dir(&self, rel_path: &str, recursive: bool) -> Result<(), WorkspaceError> {
        let entry = self.resolve_existing_non_root_entry(rel_path)?;
        let meta = fs::symlink_metadata(&entry)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(WorkspaceError::NotADirectory {
                path: rel_path.to_owned(),
            });
        }
        let canon = fs::canonicalize(&entry)?;
        if canon == self.canonical_root {
            return Err(WorkspaceError::InvalidPath {
                path: rel_path.to_owned(),
                reason: "cannot delete workspace root".into(),
            });
        }
        if !is_within_root(&canon, &self.canonical_root) {
            return Err(WorkspaceError::PathEscape {
                path: rel_path.to_owned(),
            });
        }

        if recursive {
            fs::remove_dir_all(&canon)?;
        } else {
            fs::remove_dir(&canon)?;
        }
        Ok(())
    }

    /// Resolves an existing non-root entry inside the workspace root without following a final
    /// symlink component (while still rejecting any escaping symlink).
    fn resolve_existing_non_root_entry(&self, raw: &str) -> Result<PathBuf, WorkspaceError> {
        if raw.trim().is_empty() || raw.trim() == "." {
            return Err(WorkspaceError::InvalidPath {
                path: raw.to_owned(),
                reason: "path cannot be workspace root".into(),
            });
        }
        let (resolved, exists) = self.resolve_path(raw)?;
        if resolved == self.canonical_root {
            return Err(WorkspaceError::InvalidPath {
                path: raw.to_owned(),
                reason: "path cannot be workspace root".into(),
            });
        }
        if !exists {
            return Err(WorkspaceError::NotFound {
                path: raw.to_owned(),
            });
        }

        let candidate_path = Path::new(raw);
        let candidate = if candidate_path.is_absolute() {
            candidate_path.to_path_buf()
        } else {
            let mut relative = PathBuf::new();
            for component in candidate_path.components() {
                if let Component::Normal(part) = component {
                    relative.push(part);
                }
            }
            self.canonical_root.join(relative)
        };
        let parent = candidate
            .parent()
            .ok_or_else(|| WorkspaceError::InvalidPath {
                path: raw.to_owned(),
                reason: "path has no parent directory".into(),
            })?;
        let file_name = candidate
            .file_name()
            .ok_or_else(|| WorkspaceError::InvalidPath {
                path: raw.to_owned(),
                reason: "path has no entry name".into(),
            })?;
        let canon_parent = fs::canonicalize(parent)?;
        if !is_within_root(&canon_parent, &self.canonical_root) {
            return Err(WorkspaceError::PathEscape {
                path: raw.to_owned(),
            });
        }
        let entry = canon_parent.join(file_name);
        if entry == self.canonical_root {
            return Err(WorkspaceError::InvalidPath {
                path: raw.to_owned(),
                reason: "path cannot be workspace root".into(),
            });
        }
        if !is_within_root(&entry, &self.canonical_root) {
            return Err(WorkspaceError::PathEscape {
                path: raw.to_owned(),
            });
        }
        Ok(entry)
    }

    fn load_ancestor_gitignore_rules(&self, start_dir: &Path) -> Vec<GitIgnoreRule> {
        let mut dirs = Vec::new();
        let mut cur = start_dir.parent();
        while let Some(parent) = cur {
            if !is_within_root(parent, &self.canonical_root) {
                break;
            }
            dirs.push(parent.to_path_buf());
            if parent == self.canonical_root {
                break;
            }
            cur = parent.parent();
        }
        dirs.reverse();
        let mut rules = Vec::new();
        for dir in dirs {
            let base_rel = self.relative_path(&dir).unwrap_or_default();
            let base_rel = if base_rel == "." {
                String::new()
            } else {
                base_rel
            };
            rules.extend(parse_gitignore_in_dir(&dir, &base_rel));
        }
        rules
    }

    fn collect_searchable_files(
        &self,
        dir: &Path,
        visited_dirs: &mut std::collections::BTreeSet<PathBuf>,
        ignore_rules: &mut Vec<GitIgnoreRule>,
        allowed_ignored_dir: Option<&str>,
        out: &mut Vec<PathBuf>,
    ) -> Result<(), WorkspaceError> {
        let dir_rel = self.relative_path(dir).unwrap_or_default();
        let base_rel = if dir_rel == "." {
            String::new()
        } else {
            dir_rel
        };
        let prev_rule_len = ignore_rules.len();
        ignore_rules.extend(parse_gitignore_in_dir(dir, &base_rel));

        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            entries.push(entry?);
        }
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            let file_name = entry.file_name();
            let file_name_str = file_name.to_string_lossy();
            let entry_path = entry.path();
            let file_type = entry.file_type()?;
            let is_dir_entry = file_type.is_dir();
            if is_dir_entry
                && DEFAULT_IGNORED_DIRS.contains(&file_name_str.as_ref())
                && allowed_ignored_dir != Some(file_name_str.as_ref())
            {
                continue;
            }
            let entry_rel = join_rel_child(
                if base_rel.is_empty() { "." } else { &base_rel },
                &file_name_str,
            );
            if file_type.is_symlink() {
                let Ok(target_canon) = fs::canonicalize(&entry_path) else {
                    continue;
                };
                if !is_within_root(&target_canon, &self.canonical_root) {
                    continue;
                }
                let target_is_dir = target_canon.is_dir();
                if target_is_dir
                    && DEFAULT_IGNORED_DIRS.contains(&file_name_str.as_ref())
                    && allowed_ignored_dir != Some(file_name_str.as_ref())
                {
                    continue;
                }
                if is_gitignored(ignore_rules, &entry_rel, &file_name_str, target_is_dir) {
                    continue;
                }
                if target_is_dir {
                    if visited_dirs.insert(target_canon.clone()) {
                        self.collect_searchable_files(
                            &target_canon,
                            visited_dirs,
                            ignore_rules,
                            None,
                            out,
                        )?;
                    }
                } else if target_canon.is_file() {
                    out.push(target_canon);
                }
            } else if is_dir_entry {
                if is_gitignored(ignore_rules, &entry_rel, &file_name_str, true) {
                    continue;
                }
                let canon_dir = fs::canonicalize(&entry_path)?;
                if is_within_root(&canon_dir, &self.canonical_root)
                    && visited_dirs.insert(canon_dir.clone())
                {
                    self.collect_searchable_files(
                        &canon_dir,
                        visited_dirs,
                        ignore_rules,
                        None,
                        out,
                    )?;
                }
            } else if file_type.is_file() {
                if is_gitignored(ignore_rules, &entry_rel, &file_name_str, false) {
                    continue;
                }
                out.push(entry_path);
            }
        }
        ignore_rules.truncate(prev_rule_len);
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

fn count_file_lines(path: &Path) -> Result<usize, WorkspaceError> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut buf = [0u8; 8192];
    let mut newlines = 0usize;
    let mut total_len = 0u64;
    let mut last_byte = b'\n';
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total_len += n as u64;
        newlines += buf[..n].iter().filter(|&&b| b == b'\n').count();
        last_byte = buf[n - 1];
    }
    if total_len == 0 {
        Ok(0)
    } else if last_byte == b'\n' {
        Ok(newlines)
    } else {
        Ok(newlines + 1)
    }
}

fn format_numbered_lines(content: &str, start_line: usize) -> String {
    let mut out = String::with_capacity(content.len() + 32);
    for (idx, line) in content.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let line_no = start_line.saturating_add(idx);
        out.push_str(&format!("{line_no} | {line}"));
    }
    out
}

fn compute_line_byte_spans(content: &str) -> Vec<(usize, usize)> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let bytes = content.as_bytes();
    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            spans.push((start, idx + 1));
            start = idx + 1;
        }
    }
    if start < bytes.len() {
        spans.push((start, bytes.len()));
    }
    spans
}

fn detect_binary_file_kind(path: &Path, sample: &[u8]) -> Option<(&'static str, &'static str)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => return Some(("image", "image/png")),
        Some("jpg" | "jpeg") => return Some(("image", "image/jpeg")),
        Some("gif") => return Some(("image", "image/gif")),
        Some("webp") => return Some(("image", "image/webp")),
        Some("bmp") => return Some(("image", "image/bmp")),
        Some("ico") => return Some(("image", "image/x-icon")),
        Some("tif" | "tiff") => return Some(("image", "image/tiff")),
        Some("pdf") => return Some(("pdf", "application/pdf")),
        _ => {}
    }
    if sample.starts_with(b"%PDF-") {
        return Some(("pdf", "application/pdf"));
    }
    if sample.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(("image", "image/png"));
    }
    if sample.starts_with(b"\xFF\xD8\xFF") {
        return Some(("image", "image/jpeg"));
    }
    if sample.starts_with(b"GIF87a") || sample.starts_with(b"GIF89a") {
        return Some(("image", "image/gif"));
    }
    if sample.len() >= 12 && &sample[0..4] == b"RIFF" && &sample[8..12] == b"WEBP" {
        return Some(("image", "image/webp"));
    }
    if sample.contains(&0) {
        return Some(("binary", "application/octet-stream"));
    }
    None
}

fn binary_read_result(
    path: String,
    file_kind: &str,
    mime_type: &str,
    total_bytes: u64,
) -> WorkspaceFileReadResult {
    WorkspaceFileReadResult {
        path,
        content: String::new(),
        is_binary: true,
        file_kind: file_kind.to_owned(),
        mime_type: mime_type.to_owned(),
        message: Some(format!(
            "Binary file ({mime_type}, {total_bytes} bytes); text content omitted."
        )),
        total_lines: 0,
        start_line: 0,
        end_line: 0,
        lines_read: 0,
        bytes_read: 0,
        total_bytes,
        truncated: false,
        has_more: false,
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

#[derive(Clone, Debug)]
struct GitIgnoreRule {
    base_rel: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
    regex: SimpleRegex,
}

fn parse_gitignore_in_dir(dir: &Path, base_rel: &str) -> Vec<GitIgnoreRule> {
    let gitignore_path = dir.join(".gitignore");
    let Ok(content) = fs::read_to_string(&gitignore_path) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, rest) = match line.strip_prefix('!') {
            Some(stripped) => (true, stripped),
            None => (false, line),
        };
        if rest.is_empty() {
            continue;
        }
        let (dir_only, rest) = match rest.strip_suffix('/') {
            Some(stripped) => (true, stripped),
            None => (false, rest),
        };
        if rest.is_empty() {
            continue;
        }
        let (anchored, pat) = match rest.strip_prefix('/') {
            Some(stripped) => (true, stripped),
            None => (rest.contains('/'), rest),
        };
        if pat.is_empty() {
            continue;
        }
        if let Ok(regex) = compile_glob_regex(pat) {
            rules.push(GitIgnoreRule {
                base_rel: base_rel.to_owned(),
                negated,
                dir_only,
                anchored,
                regex,
            });
        }
    }
    rules
}

fn is_gitignored(rules: &[GitIgnoreRule], rel_path: &str, file_name: &str, is_dir: bool) -> bool {
    let mut ignored = false;
    for rule in rules {
        if rule.dir_only && !is_dir {
            continue;
        }
        let sub_rel = if rule.base_rel.is_empty() {
            rel_path
        } else if let Some(rest) = rel_path
            .strip_prefix(&rule.base_rel)
            .and_then(|s| s.strip_prefix('/'))
        {
            rest
        } else {
            continue;
        };
        let matched = if rule.anchored {
            rule.regex.is_match(sub_rel)
        } else {
            rule.regex.is_match(file_name) || rule.regex.is_match(sub_rel)
        };
        if matched {
            ignored = !rule.negated;
        }
    }
    ignored
}

fn escape_regex_char(out: &mut String, ch: char) {
    if matches!(
        ch,
        '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
    ) {
        out.push('\\');
    }
    out.push(ch);
}

fn compile_glob_regex(pattern: &str) -> Result<SimpleRegex, WorkspaceError> {
    let mut out = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    let next_is_slash = i + 2 < chars.len() && chars[i + 2] == '/';
                    let prev_is_slash = i > 0 && chars[i - 1] == '/';
                    if next_is_slash {
                        out.push_str("(.+/)?");
                        i += 3;
                    } else if prev_is_slash && i + 2 == chars.len() {
                        if out.ends_with('/') {
                            out.pop();
                            out.push_str("(/.*)?");
                        } else {
                            out.push_str(".*");
                        }
                        i += 2;
                    } else {
                        out.push_str(".*");
                        i += 2;
                    }
                } else {
                    out.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                out.push_str("[^/]");
                i += 1;
            }
            '[' => {
                if let Some(close_rel) = chars[i + 1..].iter().position(|&c| c == ']') {
                    let end = i + 1 + close_rel;
                    out.push('[');
                    let mut j = i + 1;
                    if j < end && (chars[j] == '!' || chars[j] == '^') {
                        out.push('^');
                        j += 1;
                    }
                    while j < end {
                        let ch = chars[j];
                        if matches!(ch, '\\' | '[' | ']') {
                            out.push('\\');
                        }
                        out.push(ch);
                        j += 1;
                    }
                    out.push(']');
                    i = end + 1;
                } else {
                    out.push_str("\\[");
                    i += 1;
                }
            }
            '{' => {
                if let Some(close_rel) = chars[i + 1..].iter().position(|&c| c == '}') {
                    let end = i + 1 + close_rel;
                    let inner: String = chars[i + 1..end].iter().collect();
                    let parts: Vec<String> = inner
                        .split(',')
                        .map(|part| {
                            let mut seg = String::new();
                            for c in part.chars() {
                                match c {
                                    '*' => seg.push_str("[^/]*"),
                                    '?' => seg.push_str("[^/]"),
                                    other => escape_regex_char(&mut seg, other),
                                }
                            }
                            seg
                        })
                        .collect();
                    out.push('(');
                    out.push_str(&parts.join("|"));
                    out.push(')');
                    i = end + 1;
                } else {
                    out.push_str("\\{");
                    i += 1;
                }
            }
            other => {
                escape_regex_char(&mut out, other);
                i += 1;
            }
        }
    }
    out.push('$');
    SimpleRegex::compile(&out, true)
}

#[derive(Clone, Debug)]
enum RegexInst {
    Char(CharMatcher),
    StartAnchor,
    EndAnchor,
    WordBoundary(bool),
    Split(usize, usize),
    Jump(usize),
    Match,
}

#[derive(Clone, Debug)]
enum CharMatcher {
    Any,
    Literal(char),
    Digit(bool),
    Word(bool),
    Space(bool),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
        extras: Vec<CharMatcher>,
    },
}

impl CharMatcher {
    fn matches(&self, ch: char, case_sensitive: bool) -> bool {
        match self {
            Self::Any => ch != '\n',
            Self::Literal(expected) => {
                if case_sensitive {
                    ch == *expected
                } else {
                    ch.to_lowercase().eq(expected.to_lowercase())
                }
            }
            Self::Digit(neg) => ch.is_ascii_digit() ^ *neg,
            Self::Word(neg) => (ch.is_alphanumeric() || ch == '_') ^ *neg,
            Self::Space(neg) => ch.is_whitespace() ^ *neg,
            Self::Class {
                negated,
                ranges,
                extras,
            } => {
                let in_range = ranges.iter().any(|(lo, hi)| {
                    if case_sensitive {
                        ch >= *lo && ch <= *hi
                    } else {
                        let lc = ch.to_ascii_lowercase();
                        let llo = lo.to_ascii_lowercase();
                        let lhi = hi.to_ascii_lowercase();
                        lc >= llo && lc <= lhi
                    }
                });
                let in_extras = extras.iter().any(|m| m.matches(ch, case_sensitive));
                (in_range || in_extras) ^ *negated
            }
        }
    }
}

#[derive(Clone, Debug)]
struct SimpleRegex {
    program: Vec<RegexInst>,
    case_sensitive: bool,
}

const MAX_REGEX_NESTING_DEPTH: usize = 64;
const MAX_REGEX_INSTRUCTIONS: usize = 4096;

impl SimpleRegex {
    fn compile(pattern: &str, case_sensitive: bool) -> Result<Self, WorkspaceError> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut parser = RegexParser {
            chars: &chars,
            pos: 0,
            depth: 0,
            pattern,
        };
        let ast = parser.parse_alt()?;
        if parser.pos != chars.len() {
            return Err(WorkspaceError::InvalidInput(format!(
                "invalid regex `{pattern}`: unexpected token at index {}",
                parser.pos
            )));
        }
        let mut program = Vec::new();
        compile_ast(&ast, &mut program, pattern)?;
        push_regex_inst(&mut program, RegexInst::Match, pattern)?;
        Ok(Self {
            program,
            case_sensitive,
        })
    }

    fn is_match(&self, text: &str) -> bool {
        self.find_byte_start(text).is_some()
    }

    fn find_byte_start(&self, text: &str) -> Option<usize> {
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        for start_idx in 0..=chars.len() {
            if self.matches_at(&chars, start_idx) {
                return Some(chars.get(start_idx).map_or(text.len(), |(b, _)| *b));
            }
        }
        None
    }

    fn matches_at(&self, chars: &[(usize, char)], start_idx: usize) -> bool {
        let n_insts = self.program.len();
        let mut current = Vec::new();
        let mut next = Vec::new();
        let mut visited = vec![0usize; n_insts];
        let mut epoch = 1usize;

        self.add_state(&mut current, 0, chars, start_idx, &mut visited, epoch);

        for pos in start_idx..=chars.len() {
            if current
                .iter()
                .any(|&pc| matches!(self.program[pc], RegexInst::Match))
            {
                return true;
            }
            let Some(&(_, ch)) = chars.get(pos) else {
                break;
            };
            epoch += 1;
            next.clear();
            for &pc in &current {
                if let RegexInst::Char(ref matcher) = self.program[pc]
                    && matcher.matches(ch, self.case_sensitive)
                {
                    self.add_state(&mut next, pc + 1, chars, pos + 1, &mut visited, epoch);
                }
            }
            std::mem::swap(&mut current, &mut next);
            if current.is_empty() {
                break;
            }
        }
        current
            .iter()
            .any(|&pc| matches!(self.program[pc], RegexInst::Match))
    }

    fn add_state(
        &self,
        list: &mut Vec<usize>,
        pc: usize,
        chars: &[(usize, char)],
        pos: usize,
        visited: &mut [usize],
        epoch: usize,
    ) {
        if pc >= self.program.len() || visited[pc] == epoch {
            return;
        }
        visited[pc] = epoch;
        match self.program[pc] {
            RegexInst::Jump(target) => self.add_state(list, target, chars, pos, visited, epoch),
            RegexInst::Split(a, b) => {
                self.add_state(list, a, chars, pos, visited, epoch);
                self.add_state(list, b, chars, pos, visited, epoch);
            }
            RegexInst::StartAnchor => {
                if pos == 0 {
                    self.add_state(list, pc + 1, chars, pos, visited, epoch);
                }
            }
            RegexInst::EndAnchor => {
                if pos == chars.len() {
                    self.add_state(list, pc + 1, chars, pos, visited, epoch);
                }
            }
            RegexInst::WordBoundary(neg) => {
                let prev_word = pos
                    .checked_sub(1)
                    .and_then(|i| chars.get(i))
                    .is_some_and(|(_, c)| c.is_alphanumeric() || *c == '_');
                let next_word = chars
                    .get(pos)
                    .is_some_and(|(_, c)| c.is_alphanumeric() || *c == '_');
                let is_boundary = prev_word != next_word;
                if is_boundary ^ neg {
                    self.add_state(list, pc + 1, chars, pos, visited, epoch);
                }
            }
            RegexInst::Char(_) | RegexInst::Match => list.push(pc),
        }
    }
}

#[derive(Clone, Debug)]
enum RegexAst {
    Empty,
    Atom(CharMatcher),
    StartAnchor,
    EndAnchor,
    WordBoundary(bool),
    Seq(Vec<RegexAst>),
    Alt(Vec<RegexAst>),
    Repeat {
        inner: Box<RegexAst>,
        min: usize,
        max: Option<usize>,
    },
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
    depth: usize,
    pattern: &'a str,
}

impl<'a> RegexParser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alt(&mut self) -> Result<RegexAst, WorkspaceError> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap_or(RegexAst::Empty))
        } else {
            Ok(RegexAst::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<RegexAst, WorkspaceError> {
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' || ch == ')' {
                break;
            }
            items.push(self.parse_quantified()?);
        }
        if items.is_empty() {
            Ok(RegexAst::Empty)
        } else if items.len() == 1 {
            Ok(items.pop().unwrap_or(RegexAst::Empty))
        } else {
            Ok(RegexAst::Seq(items))
        }
    }

    fn parse_quantified(&mut self) -> Result<RegexAst, WorkspaceError> {
        let mut atom = self.parse_atom()?;
        loop {
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    if self.peek() == Some('?') {
                        self.pos += 1;
                    }
                    atom = RegexAst::Repeat {
                        inner: Box::new(atom),
                        min: 0,
                        max: None,
                    };
                }
                Some('+') => {
                    self.pos += 1;
                    if self.peek() == Some('?') {
                        self.pos += 1;
                    }
                    atom = RegexAst::Repeat {
                        inner: Box::new(atom),
                        min: 1,
                        max: None,
                    };
                }
                Some('?') => {
                    self.pos += 1;
                    if self.peek() == Some('?') {
                        self.pos += 1;
                    }
                    atom = RegexAst::Repeat {
                        inner: Box::new(atom),
                        min: 0,
                        max: Some(1),
                    };
                }
                Some('{') => {
                    if let Some((min, max)) = self.try_parse_brace_quantifier()? {
                        if self.peek() == Some('?') {
                            self.pos += 1;
                        }
                        atom = RegexAst::Repeat {
                            inner: Box::new(atom),
                            min,
                            max,
                        };
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        Ok(atom)
    }

    fn try_parse_brace_quantifier(
        &mut self,
    ) -> Result<Option<(usize, Option<usize>)>, WorkspaceError> {
        let saved = self.pos;
        self.pos += 1;
        let min_start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == min_start {
            self.pos = saved;
            return Ok(None);
        }
        let min_str: String = self.chars[min_start..self.pos].iter().collect();
        let min: usize = min_str.parse().unwrap_or(0).min(128);
        let max = if self.peek() == Some(',') {
            self.pos += 1;
            let max_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == max_start {
                None
            } else {
                let max_str: String = self.chars[max_start..self.pos].iter().collect();
                let parsed: usize = max_str.parse().unwrap_or(min).min(128);
                if parsed < min {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "invalid regex `{}`: repetition upper bound < lower bound",
                        self.pattern
                    )));
                }
                Some(parsed)
            }
        } else {
            Some(min)
        };
        if self.peek() != Some('}') {
            self.pos = saved;
            return Ok(None);
        }
        self.pos += 1;
        Ok(Some((min, max)))
    }

    fn parse_atom(&mut self) -> Result<RegexAst, WorkspaceError> {
        let Some(ch) = self.peek() else {
            return Ok(RegexAst::Empty);
        };
        match ch {
            '(' => {
                self.depth += 1;
                if self.depth > MAX_REGEX_NESTING_DEPTH {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "invalid regex `{}`: nesting depth exceeds {MAX_REGEX_NESTING_DEPTH}",
                        self.pattern
                    )));
                }
                self.pos += 1;
                // Skip non-capturing group prefix `(?:`
                if self.peek() == Some('?') && self.chars.get(self.pos + 1) == Some(&':') {
                    self.pos += 2;
                }
                let inner = self.parse_alt()?;
                if self.peek() != Some(')') {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "invalid regex `{}`: unclosed group `(`",
                        self.pattern
                    )));
                }
                self.pos += 1;
                self.depth -= 1;
                Ok(inner)
            }
            '[' => self.parse_char_class(),
            '.' => {
                self.pos += 1;
                Ok(RegexAst::Atom(CharMatcher::Any))
            }
            '^' => {
                self.pos += 1;
                Ok(RegexAst::StartAnchor)
            }
            '$' => {
                self.pos += 1;
                Ok(RegexAst::EndAnchor)
            }
            '\\' => {
                self.pos += 1;
                let Some(esc) = self.peek() else {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "invalid regex `{}`: trailing backslash",
                        self.pattern
                    )));
                };
                self.pos += 1;
                match esc {
                    'd' => Ok(RegexAst::Atom(CharMatcher::Digit(false))),
                    'D' => Ok(RegexAst::Atom(CharMatcher::Digit(true))),
                    'w' => Ok(RegexAst::Atom(CharMatcher::Word(false))),
                    'W' => Ok(RegexAst::Atom(CharMatcher::Word(true))),
                    's' => Ok(RegexAst::Atom(CharMatcher::Space(false))),
                    'S' => Ok(RegexAst::Atom(CharMatcher::Space(true))),
                    'b' => Ok(RegexAst::WordBoundary(false)),
                    'B' => Ok(RegexAst::WordBoundary(true)),
                    'n' => Ok(RegexAst::Atom(CharMatcher::Literal('\n'))),
                    'r' => Ok(RegexAst::Atom(CharMatcher::Literal('\r'))),
                    't' => Ok(RegexAst::Atom(CharMatcher::Literal('\t'))),
                    other => Ok(RegexAst::Atom(CharMatcher::Literal(other))),
                }
            }
            '*' | '+' | '?' => Err(WorkspaceError::InvalidInput(format!(
                "invalid regex `{}`: unexpected quantifier `{ch}`",
                self.pattern
            ))),
            other => {
                self.pos += 1;
                Ok(RegexAst::Atom(CharMatcher::Literal(other)))
            }
        }
    }

    fn parse_char_class(&mut self) -> Result<RegexAst, WorkspaceError> {
        self.pos += 1; // skip `[`
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut ranges = Vec::new();
        let mut extras = Vec::new();
        let mut first = true;
        while let Some(ch) = self.peek() {
            if ch == ']' && !first {
                self.pos += 1;
                return Ok(RegexAst::Atom(CharMatcher::Class {
                    negated,
                    ranges,
                    extras,
                }));
            }
            first = false;
            if ch == '\\' {
                self.pos += 1;
                let Some(esc) = self.peek() else {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "invalid regex `{}`: unclosed character class",
                        self.pattern
                    )));
                };
                self.pos += 1;
                match esc {
                    'd' => extras.push(CharMatcher::Digit(false)),
                    'D' => extras.push(CharMatcher::Digit(true)),
                    'w' => extras.push(CharMatcher::Word(false)),
                    'W' => extras.push(CharMatcher::Word(true)),
                    's' => extras.push(CharMatcher::Space(false)),
                    'S' => extras.push(CharMatcher::Space(true)),
                    'n' => ranges.push(('\n', '\n')),
                    'r' => ranges.push(('\r', '\r')),
                    't' => ranges.push(('\t', '\t')),
                    other => ranges.push((other, other)),
                }
            } else {
                self.pos += 1;
                if self.peek() == Some('-')
                    && let Some(hi) = self.chars.get(self.pos + 1).copied()
                    && hi != ']'
                {
                    self.pos += 2;
                    ranges.push((ch, hi));
                } else {
                    ranges.push((ch, ch));
                }
            }
        }
        Err(WorkspaceError::InvalidInput(format!(
            "invalid regex `{}`: unclosed character class `[`",
            self.pattern
        )))
    }
}

fn push_regex_inst(
    prog: &mut Vec<RegexInst>,
    inst: RegexInst,
    pattern: &str,
) -> Result<(), WorkspaceError> {
    if prog.len() >= MAX_REGEX_INSTRUCTIONS {
        return Err(WorkspaceError::InvalidInput(format!(
            "invalid regex `{pattern}`: compiled size exceeds {MAX_REGEX_INSTRUCTIONS} instructions"
        )));
    }
    prog.push(inst);
    Ok(())
}

fn compile_ast(
    ast: &RegexAst,
    prog: &mut Vec<RegexInst>,
    pattern: &str,
) -> Result<(), WorkspaceError> {
    match ast {
        RegexAst::Empty => Ok(()),
        RegexAst::Atom(m) => push_regex_inst(prog, RegexInst::Char(m.clone()), pattern),
        RegexAst::StartAnchor => push_regex_inst(prog, RegexInst::StartAnchor, pattern),
        RegexAst::EndAnchor => push_regex_inst(prog, RegexInst::EndAnchor, pattern),
        RegexAst::WordBoundary(neg) => {
            push_regex_inst(prog, RegexInst::WordBoundary(*neg), pattern)
        }
        RegexAst::Seq(items) => {
            for item in items {
                compile_ast(item, prog, pattern)?;
            }
            Ok(())
        }
        RegexAst::Alt(branches) => {
            if branches.is_empty() {
                return Ok(());
            }
            let mut jump_ends = Vec::new();
            for (idx, branch) in branches.iter().enumerate() {
                let is_last = idx + 1 == branches.len();
                if is_last {
                    compile_ast(branch, prog, pattern)?;
                } else {
                    let split_pos = prog.len();
                    push_regex_inst(prog, RegexInst::Split(0, 0), pattern)?;
                    let first_start = prog.len();
                    compile_ast(branch, prog, pattern)?;
                    let jump_pos = prog.len();
                    push_regex_inst(prog, RegexInst::Jump(0), pattern)?;
                    jump_ends.push(jump_pos);
                    let next_start = prog.len();
                    prog[split_pos] = RegexInst::Split(first_start, next_start);
                }
            }
            let end = prog.len();
            for jp in jump_ends {
                prog[jp] = RegexInst::Jump(end);
            }
            Ok(())
        }
        RegexAst::Repeat { inner, min, max } => {
            for _ in 0..*min {
                compile_ast(inner, prog, pattern)?;
            }
            match max {
                Some(hi) => {
                    for _ in *min..*hi {
                        let split_pos = prog.len();
                        push_regex_inst(prog, RegexInst::Split(0, 0), pattern)?;
                        let body_start = prog.len();
                        compile_ast(inner, prog, pattern)?;
                        let after = prog.len();
                        prog[split_pos] = RegexInst::Split(body_start, after);
                    }
                }
                None => {
                    let split_pos = prog.len();
                    push_regex_inst(prog, RegexInst::Split(0, 0), pattern)?;
                    let body_start = prog.len();
                    compile_ast(inner, prog, pattern)?;
                    push_regex_inst(prog, RegexInst::Jump(split_pos), pattern)?;
                    let after = prog.len();
                    prog[split_pos] = RegexInst::Split(body_start, after);
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod regex_bounds_tests {
    use super::{SimpleRegex, WorkspaceError};

    #[test]
    fn regex_rejects_pathological_quantifier_expansion_and_deep_nesting() {
        let blowup = SimpleRegex::compile("((a{100}){100}){100}", true);
        assert!(matches!(blowup, Err(WorkspaceError::InvalidInput(_))));

        let deep = format!("{}a{}", "(".repeat(80), ")".repeat(80));
        let nested = SimpleRegex::compile(&deep, true);
        assert!(matches!(nested, Err(WorkspaceError::InvalidInput(_))));
    }
}
