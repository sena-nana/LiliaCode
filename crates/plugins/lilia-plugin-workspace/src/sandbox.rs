use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use regex::{Regex, RegexBuilder};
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

/// Resolves a conversation/session-scoped [`WorkspaceSandbox`] on demand.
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

/// Tree-oriented directory or file entry used by lazy explorer loading and workspace filtering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceTreeEntry {
    pub path: String,
    pub name: String,
    pub parent_path: String,
    pub is_dir: bool,
    pub depth: usize,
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

/// Changing a file means reading it first, so two conversations must not do it at the same time.
pub fn hold_file_changes() -> MutexGuard<'static, ()> {
    static CHANGES: Mutex<()> = Mutex::new(());
    CHANGES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
            let mut visited_dirs = BTreeSet::new();
            visited_dirs.insert(start.clone());
            let mut ignore_stack = self.load_ancestor_gitignore_stack(&start, false);
            let mut ignored_truncated = false;
            self.collect_searchable_files(
                &start,
                if start_rel == "." { "" } else { &start_rel },
                0,
                None,
                None,
                &mut visited_dirs,
                &mut ignore_stack,
                allowed_ignored_dir,
                &mut files,
                &mut ignored_truncated,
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
        let mut visited_dirs = BTreeSet::new();
        visited_dirs.insert(self.canonical_root.clone());
        let mut ignore_stack = Vec::new();
        let mut files = Vec::new();
        let mut truncated = false;
        self.collect_searchable_files(
            &self.canonical_root,
            "",
            0,
            None,
            None,
            &mut visited_dirs,
            &mut ignore_stack,
            None,
            &mut files,
            &mut truncated,
        )?;
        files.sort();
        Ok(files)
    }

    /// Collects non-gitignored, non-default-ignored regular files bounded by `max_files` and `max_depth`.
    pub fn collect_workspace_files_bounded(
        &self,
        max_files: usize,
        max_depth: usize,
    ) -> Result<(Vec<PathBuf>, bool), WorkspaceError> {
        let mut visited_dirs = BTreeSet::new();
        visited_dirs.insert(self.canonical_root.clone());
        let mut ignore_stack = Vec::new();
        let mut files = Vec::with_capacity(max_files.min(512));
        let mut truncated = false;
        self.collect_searchable_files(
            &self.canonical_root,
            "",
            0,
            Some(max_depth),
            Some(max_files),
            &mut visited_dirs,
            &mut ignore_stack,
            None,
            &mut files,
            &mut truncated,
        )?;
        files.sort();
        Ok((files, truncated))
    }

    /// Lists a single directory level inside the sandbox for lazy explorer trees.
    ///
    /// Preserves empty directories while filtering default noise directories, escaping symlinks,
    /// and `.gitignore` rules inherited from ancestor directories.
    pub fn list_workspace_dir(&self, rel_dir: &str) -> Result<Vec<WorkspaceTreeEntry>, WorkspaceError> {
        let target = if rel_dir.trim().is_empty() { "." } else { rel_dir.trim() };
        let resolved = self.resolve_existing(target)?;
        if !resolved.is_dir() {
            return Err(WorkspaceError::NotADirectory {
                path: target.to_owned(),
            });
        }
        let parent_rel = self.relative_path(&resolved)?;
        let parent_path = if parent_rel == "." {
            String::new()
        } else {
            parent_rel
        };
        let depth = if parent_path.is_empty() {
            0
        } else {
            parent_path.split('/').count()
        };
        let ignore_stack = self.load_ancestor_gitignore_stack(&resolved, true);
        let mut entries = Vec::new();

        for dir_entry in fs::read_dir(&resolved)? {
            let dir_entry = dir_entry?;
            let file_type = dir_entry.file_type()?;
            let name = dir_entry.file_name().to_string_lossy().into_owned();
            let entry_path = dir_entry.path();
            let is_dir = if file_type.is_symlink() {
                let Ok(target_canon) = fs::canonicalize(&entry_path) else {
                    continue;
                };
                if !is_within_root(&target_canon, &self.canonical_root) {
                    continue;
                }
                if target_canon.is_dir() {
                    true
                } else if target_canon.is_file() {
                    false
                } else {
                    continue;
                }
            } else if file_type.is_dir() {
                true
            } else if file_type.is_file() {
                false
            } else {
                continue;
            };
            if is_dir && DEFAULT_IGNORED_DIRS.contains(&name.as_str()) {
                continue;
            }
            if is_path_gitignored(&ignore_stack, &entry_path, is_dir) {
                continue;
            }
            let path = if parent_path.is_empty() {
                name.clone()
            } else {
                format!("{parent_path}/{name}")
            };
            entries.push(WorkspaceTreeEntry {
                path,
                name,
                parent_path: parent_path.clone(),
                is_dir,
                depth,
            });
        }

        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    /// Searches workspace file and directory names/paths for `query`, returning matched entries
    /// together with their ancestor directories up to `max_matches` hits.
    pub fn filter_workspace_entries(
        &self,
        query: &str,
        max_matches: usize,
        max_depth: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Vec<WorkspaceTreeEntry>, bool), WorkspaceError> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() || max_matches == 0 {
            return Ok((Vec::new(), false));
        }

        let mut visited_dirs = BTreeSet::new();
        visited_dirs.insert(self.canonical_root.clone());
        let mut ignore_stack = Vec::new();
        let mut matched = Vec::new();
        let mut truncated = false;

        self.collect_filtered_entries(
            &self.canonical_root,
            "",
            0,
            max_depth,
            max_matches,
            &needle,
            cancel,
            &mut visited_dirs,
            &mut ignore_stack,
            &mut matched,
            &mut truncated,
        )?;

        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Ok((Vec::new(), false));
        }

        let mut children_map: BTreeMap<String, Vec<(bool, String, String)>> = BTreeMap::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (rel_path, is_dir) in matched {
            let segments: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
            let mut parent = String::new();
            for (idx, seg) in segments.iter().enumerate() {
                let seg_is_dir = idx + 1 < segments.len() || is_dir;
                let full_path = if parent.is_empty() {
                    (*seg).to_owned()
                } else {
                    format!("{parent}/{seg}")
                };
                if seen.insert(full_path.clone()) {
                    children_map.entry(parent.clone()).or_default().push((
                        seg_is_dir,
                        (*seg).to_owned(),
                        full_path.clone(),
                    ));
                }
                parent = full_path;
            }
        }

        fn emit_sorted_filtered_tree(
            parent: &str,
            depth: usize,
            children_map: &mut BTreeMap<String, Vec<(bool, String, String)>>,
            out: &mut Vec<WorkspaceTreeEntry>,
        ) {
            let Some(mut children) = children_map.remove(parent) else {
                return;
            };
            children.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
                    .then_with(|| a.1.cmp(&b.1))
            });
            for (is_dir, name, rel_path) in children {
                out.push(WorkspaceTreeEntry {
                    path: rel_path.clone(),
                    name,
                    parent_path: parent.to_owned(),
                    is_dir,
                    depth,
                });
                if is_dir {
                    emit_sorted_filtered_tree(&rel_path, depth + 1, children_map, out);
                }
            }
        }

        let mut entries = Vec::new();
        emit_sorted_filtered_tree("", 0, &mut children_map, &mut entries);
        Ok((entries, truncated))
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
            Some(compile_workspace_regex(query, case_sensitive)?)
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
            let mut visited_dirs = BTreeSet::new();
            visited_dirs.insert(start.clone());
            let mut ignore_stack = self.load_ancestor_gitignore_stack(&start, false);
            let mut ignored_truncated = false;
            self.collect_searchable_files(
                &start,
                if start_rel == "." { "" } else { &start_rel },
                0,
                None,
                None,
                &mut visited_dirs,
                &mut ignore_stack,
                None,
                &mut files,
                &mut ignored_truncated,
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
                    re.find(line_text).map(|m| m.start() + 1)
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

        let _changes = hold_file_changes();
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

    fn load_ancestor_gitignore_stack(&self, start_dir: &Path, include_self: bool) -> Vec<Gitignore> {
        let mut dirs = Vec::new();
        if include_self && is_within_root(start_dir, &self.canonical_root) {
            dirs.push(start_dir.to_path_buf());
        }
        let mut cur = if start_dir == self.canonical_root {
            None
        } else {
            start_dir.parent()
        };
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
        dirs.into_iter()
            .filter_map(|dir| load_gitignore_in_dir(&dir))
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_searchable_files(
        &self,
        dir: &Path,
        base_rel: &str,
        depth: usize,
        max_depth: Option<usize>,
        max_files: Option<usize>,
        visited_dirs: &mut BTreeSet<PathBuf>,
        ignore_stack: &mut Vec<Gitignore>,
        allowed_ignored_dir: Option<&str>,
        out: &mut Vec<PathBuf>,
        truncated: &mut bool,
    ) -> Result<(), WorkspaceError> {
        if max_files.is_some_and(|limit| out.len() >= limit) {
            *truncated = true;
            return Ok(());
        }
        let prev_stack_len = ignore_stack.len();
        if let Some(gi) = load_gitignore_in_dir(dir) {
            ignore_stack.push(gi);
        }

        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            entries.push(entry?);
        }
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            if max_files.is_some_and(|limit| out.len() >= limit) {
                *truncated = true;
                break;
            }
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
                if base_rel.is_empty() { "." } else { base_rel },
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
                if is_path_gitignored(ignore_stack, &entry_path, target_is_dir) {
                    continue;
                }
                if target_is_dir {
                    if max_depth.is_none_or(|md| depth < md)
                        && visited_dirs.insert(target_canon.clone())
                    {
                        self.collect_searchable_files(
                            &target_canon,
                            &entry_rel,
                            depth + 1,
                            max_depth,
                            max_files,
                            visited_dirs,
                            ignore_stack,
                            None,
                            out,
                            truncated,
                        )?;
                    }
                } else if target_canon.is_file() {
                    if max_files.is_some_and(|limit| out.len() >= limit) {
                        *truncated = true;
                        break;
                    }
                    out.push(target_canon);
                }
            } else if is_dir_entry {
                if is_path_gitignored(ignore_stack, &entry_path, true) {
                    continue;
                }
                if max_depth.is_none_or(|md| depth < md) && visited_dirs.insert(entry_path.clone()) {
                    self.collect_searchable_files(
                        &entry_path,
                        &entry_rel,
                        depth + 1,
                        max_depth,
                        max_files,
                        visited_dirs,
                        ignore_stack,
                        None,
                        out,
                        truncated,
                    )?;
                }
            } else if file_type.is_file() {
                if is_path_gitignored(ignore_stack, &entry_path, false) {
                    continue;
                }
                if max_files.is_some_and(|limit| out.len() >= limit) {
                    *truncated = true;
                    break;
                }
                out.push(entry_path);
            }
        }
        ignore_stack.truncate(prev_stack_len);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_filtered_entries(
        &self,
        dir: &Path,
        base_rel: &str,
        depth: usize,
        max_depth: usize,
        max_matches: usize,
        needle: &str,
        cancel: Option<&AtomicBool>,
        visited_dirs: &mut BTreeSet<PathBuf>,
        ignore_stack: &mut Vec<Gitignore>,
        matched: &mut Vec<(String, bool)>,
        truncated: &mut bool,
    ) -> Result<(), WorkspaceError> {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Ok(());
        }
        if matched.len() >= max_matches {
            *truncated = true;
            return Ok(());
        }
        let prev_stack_len = ignore_stack.len();
        if let Some(gi) = load_gitignore_in_dir(dir) {
            ignore_stack.push(gi);
        }

        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            entries.push(entry?);
        }
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                break;
            }
            if matched.len() >= max_matches {
                *truncated = true;
                break;
            }
            let file_name = entry.file_name();
            let file_name_str = file_name.to_string_lossy();
            let entry_path = entry.path();
            let file_type = entry.file_type()?;
            let entry_rel = join_rel_child(
                if base_rel.is_empty() { "." } else { base_rel },
                &file_name_str,
            );

            if file_type.is_symlink() {
                let Ok(target_canon) = fs::canonicalize(&entry_path) else {
                    continue;
                };
                if !is_within_root(&target_canon, &self.canonical_root) {
                    continue;
                }
                let is_dir = target_canon.is_dir();
                if !is_dir && !target_canon.is_file() {
                    continue;
                }
                if is_dir && DEFAULT_IGNORED_DIRS.contains(&file_name_str.as_ref()) {
                    continue;
                }
                if is_path_gitignored(ignore_stack, &entry_path, is_dir) {
                    continue;
                }
                if file_name_str.to_ascii_lowercase().contains(needle)
                    || entry_rel.to_ascii_lowercase().contains(needle)
                {
                    matched.push((entry_rel.clone(), is_dir));
                    if matched.len() >= max_matches {
                        *truncated = true;
                        break;
                    }
                }
                if is_dir && depth < max_depth && visited_dirs.insert(target_canon.clone()) {
                    self.collect_filtered_entries(
                        &target_canon,
                        &entry_rel,
                        depth + 1,
                        max_depth,
                        max_matches,
                        needle,
                        cancel,
                        visited_dirs,
                        ignore_stack,
                        matched,
                        truncated,
                    )?;
                }
            } else if file_type.is_dir() {
                if DEFAULT_IGNORED_DIRS.contains(&file_name_str.as_ref()) {
                    continue;
                }
                if is_path_gitignored(ignore_stack, &entry_path, true) {
                    continue;
                }
                if file_name_str.to_ascii_lowercase().contains(needle)
                    || entry_rel.to_ascii_lowercase().contains(needle)
                {
                    matched.push((entry_rel.clone(), true));
                    if matched.len() >= max_matches {
                        *truncated = true;
                        break;
                    }
                }
                if depth < max_depth && visited_dirs.insert(entry_path.clone()) {
                    self.collect_filtered_entries(
                        &entry_path,
                        &entry_rel,
                        depth + 1,
                        max_depth,
                        max_matches,
                        needle,
                        cancel,
                        visited_dirs,
                        ignore_stack,
                        matched,
                        truncated,
                    )?;
                }
            } else if file_type.is_file() {
                if is_path_gitignored(ignore_stack, &entry_path, false) {
                    continue;
                }
                if file_name_str.to_ascii_lowercase().contains(needle)
                    || entry_rel.to_ascii_lowercase().contains(needle)
                {
                    matched.push((entry_rel, false));
                    if matched.len() >= max_matches {
                        *truncated = true;
                        break;
                    }
                }
            }
        }
        ignore_stack.truncate(prev_stack_len);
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

fn load_gitignore_in_dir(dir: &Path) -> Option<Gitignore> {
    let gitignore_path = dir.join(".gitignore");
    if !gitignore_path.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(dir);
    let _ = builder.add(gitignore_path);
    builder.build().ok()
}

fn is_path_gitignored(stack: &[Gitignore], abs_path: &Path, is_dir: bool) -> bool {
    let mut ignored = false;
    for gi in stack {
        match gi.matched(abs_path, is_dir) {
            ignore::Match::Ignore(_) => ignored = true,
            ignore::Match::Whitelist(_) => ignored = false,
            ignore::Match::None => {}
        }
    }
    ignored
}

fn compile_workspace_regex(pattern: &str, case_sensitive: bool) -> Result<Regex, WorkspaceError> {
    RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(2 * 1024 * 1024)
        .nest_limit(64)
        .build()
        .map_err(|err| WorkspaceError::InvalidInput(format!("invalid regex `{pattern}`: {err}")))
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

fn compile_glob_regex(pattern: &str) -> Result<Regex, WorkspaceError> {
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
    compile_workspace_regex(&out, true)
}

#[cfg(test)]
mod regex_bounds_tests {
    use std::sync::atomic::AtomicBool;

    use super::{WorkspaceError, WorkspaceSandbox, compile_workspace_regex};

    #[test]
    fn regex_rejects_pathological_quantifier_expansion_and_deep_nesting() {
        let blowup = compile_workspace_regex("((a{100}){100}){100}", true);
        assert!(matches!(blowup, Err(WorkspaceError::InvalidInput(_))));

        let deep = format!("{}a{}", "(".repeat(80), ")".repeat(80));
        let nested = compile_workspace_regex(&deep, true);
        assert!(matches!(nested, Err(WorkspaceError::InvalidInput(_))));
    }

    #[test]
    fn gitignore_and_bounded_collection_behave_accurately() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join(".gitignore"),
            "*.log\n!keep.log\n**/cache/\nprefix_*\n/root_only\n",
        )
        .expect("write gitignore");
        std::fs::write(dir.path().join("app.log"), b"ignored").expect("write app.log");
        std::fs::write(dir.path().join("keep.log"), b"kept").expect("write keep.log");
        std::fs::write(dir.path().join("prefix_temp.txt"), b"ignored").expect("write prefix");
        std::fs::write(dir.path().join("root_only"), b"ignored").expect("write root_only");
        std::fs::create_dir_all(dir.path().join("nested/cache")).expect("create cache");
        std::fs::write(dir.path().join("nested/cache/a.txt"), b"ignored").expect("write cached");
        std::fs::create_dir_all(dir.path().join("nested/sub")).expect("create sub");
        std::fs::write(dir.path().join("nested/root_only"), b"kept").expect("write nested root_only");
        std::fs::write(dir.path().join("nested/sub/deep.txt"), b"deep").expect("write deep");

        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        let full = sandbox.collect_workspace_files().expect("full collect");
        let rels: Vec<String> = full
            .iter()
            .map(|p| sandbox.relative_path(p).expect("rel"))
            .collect();
        assert_eq!(
            rels,
            vec![
                ".gitignore",
                "keep.log",
                "nested/root_only",
                "nested/sub/deep.txt"
            ]
        );

        let (depth_limited, depth_truncated) = sandbox
            .collect_workspace_files_bounded(100, 1)
            .expect("depth bounded");
        let depth_rels: Vec<String> = depth_limited
            .iter()
            .map(|p| sandbox.relative_path(p).expect("rel"))
            .collect();
        assert!(!depth_truncated);
        assert_eq!(depth_rels, vec![".gitignore", "keep.log", "nested/root_only"]);

        let (count_limited, count_truncated) = sandbox
            .collect_workspace_files_bounded(2, 12)
            .expect("count bounded");
        assert!(count_truncated);
        assert_eq!(count_limited.len(), 2);
    }

    #[test]
    fn list_workspace_dir_returns_single_level_including_empty_dirs_and_respects_gitignore() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(".gitignore"), "*.log\nignored_dir/\n")
            .expect("write gitignore");
        std::fs::create_dir_all(dir.path().join("empty_dir")).expect("create empty_dir");
        std::fs::create_dir_all(dir.path().join("src/nested")).expect("create src/nested");
        std::fs::create_dir_all(dir.path().join("ignored_dir")).expect("create ignored_dir");
        std::fs::create_dir_all(dir.path().join("target/debug")).expect("create target");
        std::fs::write(dir.path().join("src/lib.rs"), b"pub fn x() {}\n").expect("write lib.rs");
        std::fs::write(dir.path().join("src/nested/deep.rs"), b"").expect("write deep.rs");
        std::fs::write(dir.path().join("app.log"), b"ignored").expect("write app.log");
        std::fs::write(dir.path().join("README.md"), b"hi").expect("write README");

        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        let root_entries = sandbox.list_workspace_dir("").expect("list root");
        let root_paths: Vec<(&str, bool)> = root_entries
            .iter()
            .map(|e| (e.path.as_str(), e.is_dir))
            .collect();
        assert_eq!(
            root_paths,
            vec![
                ("empty_dir", true),
                ("src", true),
                (".gitignore", false),
                ("README.md", false),
            ]
        );
        assert!(root_entries.iter().all(|e| e.depth == 0));

        let src_entries = sandbox.list_workspace_dir("src").expect("list src");
        let src_paths: Vec<(&str, bool, usize)> = src_entries
            .iter()
            .map(|e| (e.path.as_str(), e.is_dir, e.depth))
            .collect();
        assert_eq!(
            src_paths,
            vec![("src/nested", true, 1), ("src/lib.rs", false, 1)]
        );
    }

    #[test]
    fn filter_workspace_entries_returns_ancestors_caps_results_and_supports_cancel() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src/app")).expect("create src/app");
        std::fs::create_dir_all(dir.path().join("docs")).expect("create docs");
        std::fs::write(dir.path().join("src/app/tree_1.rs"), b"").expect("write tree_1");
        std::fs::write(dir.path().join("src/app/tree_2.rs"), b"").expect("write tree_2");
        std::fs::write(dir.path().join("docs/tree_guide.md"), b"").expect("write tree_guide");
        std::fs::write(dir.path().join("README.md"), b"").expect("write readme");

        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        let (matched, truncated) = sandbox
            .filter_workspace_entries("tree", 10, 12, None)
            .expect("filter");
        assert!(!truncated);
        let paths: Vec<&str> = matched.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "docs",
                "docs/tree_guide.md",
                "src",
                "src/app",
                "src/app/tree_1.rs",
                "src/app/tree_2.rs",
            ]
        );

        let (capped, was_truncated) = sandbox
            .filter_workspace_entries("tree", 1, 12, None)
            .expect("capped filter");
        assert!(was_truncated);
        assert_eq!(capped.iter().filter(|e| !e.is_dir).count(), 1);

        let cancel = AtomicBool::new(true);
        let (cancelled, cancel_truncated) = sandbox
            .filter_workspace_entries("tree", 10, 12, Some(&cancel))
            .expect("cancelled filter");
        assert!(cancelled.is_empty());
        assert!(!cancel_truncated);
    }
}
