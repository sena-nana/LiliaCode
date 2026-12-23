use serde::{Deserialize, Serialize};

/// Single line inside a unified diff hunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLine {
    Context(String),
    Added(String),
    Removed(String),
}

impl DiffLine {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Context(text) | Self::Added(text) | Self::Removed(text) => text,
        }
    }

    pub fn prefix(&self) -> char {
        match self {
            Self::Context(_) => ' ',
            Self::Added(_) => '+',
            Self::Removed(_) => '-',
        }
    }
}

/// Single hunk inside a unified diff file entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub header: String,
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub lines: Vec<DiffLine>,
}

/// A hunk as it was shown to the user, used to find the same change again after the diff moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownHunk {
    pub header: String,
    /// Lines with their diff prefix. A long hunk may list only its first lines.
    pub lines: Vec<String>,
}

impl ShownHunk {
    /// Whether `lines` covers the whole hunk.
    pub fn is_whole(&self) -> bool {
        let count = |skip: char| {
            self.lines
                .iter()
                .filter(|line| !line.starts_with(skip))
                .count()
        };
        parse_hunk_header(&self.header).is_some_and(|(_, old_lines, _, new_lines)| {
            count('+') == old_lines && count('-') == new_lines
        })
    }

    /// Compares position on the side that stays fixed while other hunks are staged or unstaged:
    /// the working tree for unstaged changes, `HEAD` for staged ones.
    pub(crate) fn matches(&self, hunk: &DiffHunk, staged: bool) -> bool {
        let Some((old_start, old_lines, new_start, new_lines)) = parse_hunk_header(&self.header)
        else {
            return false;
        };
        let same_place = if staged {
            old_start == hunk.old_start
        } else {
            new_start == hunk.new_start
        };
        same_place
            && old_lines == hunk.old_lines
            && new_lines == hunk.new_lines
            && self.lines.len() <= hunk.lines.len()
            && self
                .lines
                .iter()
                .zip(&hunk.lines)
                .all(|(shown, line)| shown.strip_prefix(line.prefix()) == Some(line.as_str()))
    }
}

/// Structured unified diff for a single file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub path: String,
    pub is_binary: bool,
    pub hunks: Vec<DiffHunk>,
}

#[derive(Default)]
struct PendingFile {
    old_path: Option<String>,
    new_path: Option<String>,
    fallback_path: Option<String>,
    created: bool,
    deleted: bool,
    is_binary: bool,
    hunks: Vec<DiffHunk>,
}

impl PendingFile {
    fn into_diff_file(mut self) -> Option<DiffFile> {
        // Binary and empty files have no lines that name each side.
        if self.old_path.is_none() && self.new_path.is_none() {
            self.old_path = self.fallback_path.clone().filter(|_| !self.created);
            self.new_path = self.fallback_path.clone().filter(|_| !self.deleted);
        }
        let path = self
            .new_path
            .clone()
            .or_else(|| self.old_path.clone())
            .or(self.fallback_path)?;
        Some(DiffFile {
            old_path: self.old_path,
            new_path: self.new_path,
            path,
            is_binary: self.is_binary,
            hunks: self.hunks,
        })
    }
}

/// Parses standard `git diff` / unified diff text into structured [`DiffFile`] entries.
pub fn parse_unified_diff(diff: &str) -> Vec<DiffFile> {
    let mut files = Vec::new();
    let mut current_file: Option<PendingFile> = None;
    let mut current_hunk: Option<DiffHunk> = None;
    let mut rem_old: usize = 0;
    let mut rem_new: usize = 0;

    let flush_hunk = |file: &mut Option<PendingFile>, hunk: &mut Option<DiffHunk>| {
        if let Some(finished) = hunk.take()
            && let Some(target) = file.as_mut()
        {
            target.hunks.push(finished);
        }
    };

    let flush_file =
        |files: &mut Vec<DiffFile>, file: &mut Option<PendingFile>, hunk: &mut Option<DiffHunk>| {
            flush_hunk(file, hunk);
            if let Some(pending) = file.take()
                && let Some(finished) = pending.into_diff_file()
            {
                files.push(finished);
            }
        };

    for raw_line in diff.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if let Some((old_header, new_header)) = parse_diff_git_header(line) {
            flush_file(&mut files, &mut current_file, &mut current_hunk);
            rem_old = 0;
            rem_new = 0;
            current_file = Some(PendingFile {
                fallback_path: Some(new_header.or(old_header).unwrap_or_default()),
                ..Default::default()
            });
            continue;
        }

        let in_active_hunk = current_hunk.is_some() && (rem_old > 0 || rem_new > 0);
        if in_active_hunk {
            if line == r"\ No newline at end of file" {
                continue;
            }
            if let Some(rest) = line.strip_prefix('+') {
                if let Some(hunk) = current_hunk.as_mut() {
                    hunk.lines.push(DiffLine::Added(rest.to_owned()));
                }
                rem_new = rem_new.saturating_sub(1);
                continue;
            }
            if let Some(rest) = line.strip_prefix('-') {
                if let Some(hunk) = current_hunk.as_mut() {
                    hunk.lines.push(DiffLine::Removed(rest.to_owned()));
                }
                rem_old = rem_old.saturating_sub(1);
                continue;
            }
            if let Some(rest) = line.strip_prefix(' ') {
                if let Some(hunk) = current_hunk.as_mut() {
                    hunk.lines.push(DiffLine::Context(rest.to_owned()));
                }
                rem_old = rem_old.saturating_sub(1);
                rem_new = rem_new.saturating_sub(1);
                continue;
            }
            if line.is_empty() {
                if let Some(hunk) = current_hunk.as_mut() {
                    hunk.lines.push(DiffLine::Context(String::new()));
                }
                rem_old = rem_old.saturating_sub(1);
                rem_new = rem_new.saturating_sub(1);
                continue;
            }
        }

        if current_hunk.is_none()
            && let Some(file) = current_file.as_mut()
        {
            file.created |= line.starts_with("new file mode ");
            file.deleted |= line.starts_with("deleted file mode ");
        }

        if let Some(old_spec) = line.strip_prefix("--- ") {
            let parsed = parse_header_path(old_spec, "a/");
            if current_file.is_none()
                || current_hunk.is_some()
                || current_file
                    .as_ref()
                    .is_some_and(|file| file.old_path.is_some() || file.new_path.is_some())
            {
                flush_file(&mut files, &mut current_file, &mut current_hunk);
                rem_old = 0;
                rem_new = 0;
                current_file = Some(PendingFile::default());
            }
            if let Some(file) = current_file.as_mut() {
                file.old_path = parsed;
            }
            continue;
        }

        if let Some(new_spec) = line.strip_prefix("+++ ") {
            let parsed = parse_header_path(new_spec, "b/");
            let file = current_file.get_or_insert_with(PendingFile::default);
            file.new_path = parsed;
            continue;
        }

        if line.starts_with("GIT binary patch")
            || (line.starts_with("Binary files ") && line.ends_with(" differ"))
        {
            let file = current_file.get_or_insert_with(PendingFile::default);
            file.is_binary = true;
            continue;
        }

        if let Some((old_start, old_lines, new_start, new_lines)) = parse_hunk_header(line) {
            flush_hunk(&mut current_file, &mut current_hunk);
            rem_old = old_lines;
            rem_new = new_lines;
            current_hunk = Some(DiffHunk {
                header: line.to_owned(),
                old_start,
                old_lines,
                new_start,
                new_lines,
                lines: Vec::new(),
            });
            continue;
        }

        if line == r"\ No newline at end of file" {
            continue;
        }

        if let Some(hunk) = current_hunk.as_mut() {
            if let Some(rest) = line.strip_prefix('+') {
                hunk.lines.push(DiffLine::Added(rest.to_owned()));
            } else if let Some(rest) = line.strip_prefix('-') {
                hunk.lines.push(DiffLine::Removed(rest.to_owned()));
            } else if let Some(rest) = line.strip_prefix(' ') {
                hunk.lines.push(DiffLine::Context(rest.to_owned()));
            }
        }
    }

    flush_file(&mut files, &mut current_file, &mut current_hunk);
    files
}

/// Renders a single hunk from a structured [`DiffFile`] as a valid unified diff patch.
pub fn render_single_hunk_patch(file: &DiffFile, hunk_index: usize) -> Option<String> {
    let hunk = file.hunks.get(hunk_index)?;
    let old_header = match &file.old_path {
        Some(path) => format!("--- a/{path}"),
        None => "--- /dev/null".to_owned(),
    };
    let new_header = match &file.new_path {
        Some(path) => format!("+++ b/{path}"),
        None => "+++ /dev/null".to_owned(),
    };

    let mut old_count = 0usize;
    let mut new_count = 0usize;
    for line in &hunk.lines {
        match line {
            DiffLine::Context(_) => {
                old_count += 1;
                new_count += 1;
            }
            DiffLine::Removed(_) => old_count += 1,
            DiffLine::Added(_) => new_count += 1,
        }
    }

    let mut patch = String::new();
    patch.push_str(&old_header);
    patch.push('\n');
    patch.push_str(&new_header);
    patch.push('\n');
    patch.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        hunk.old_start, old_count, hunk.new_start, new_count
    ));
    for line in &hunk.lines {
        patch.push(line.prefix());
        patch.push_str(line.as_str());
        patch.push('\n');
    }
    Some(patch)
}

/// Extracts exact raw unified patch text for hunk `hunk_index` from a single-file `git diff` output,
/// preserving original CRLF/LF line endings and `\ No newline at end of file` markers for `git apply`.
pub fn extract_single_hunk_patch_from_raw(raw_diff: &str, hunk_index: usize) -> Option<String> {
    let mut header_lines: Vec<&str> = Vec::new();
    let mut hunks: Vec<Vec<&str>> = Vec::new();
    let mut current_hunk: Option<Vec<&str>> = None;
    let mut rem_old: usize = 0;
    let mut rem_new: usize = 0;

    for raw_segment in raw_diff.split_inclusive('\n') {
        let line = raw_segment.trim_end_matches(['\r', '\n']);
        let in_active_hunk = current_hunk.is_some() && (rem_old > 0 || rem_new > 0);
        if in_active_hunk {
            if let Some(hunk) = current_hunk.as_mut() {
                hunk.push(raw_segment);
            }
            if line == r"\ No newline at end of file" {
                continue;
            }
            if line.starts_with('+') {
                rem_new = rem_new.saturating_sub(1);
            } else if line.starts_with('-') {
                rem_old = rem_old.saturating_sub(1);
            } else {
                rem_old = rem_old.saturating_sub(1);
                rem_new = rem_new.saturating_sub(1);
            }
            continue;
        }

        if line == r"\ No newline at end of file" {
            if let Some(hunk) = current_hunk.as_mut() {
                hunk.push(raw_segment);
            }
            continue;
        }

        if let Some((_, old_lines, _, new_lines)) = parse_hunk_header(line) {
            if let Some(finished) = current_hunk.take() {
                hunks.push(finished);
            }
            rem_old = old_lines;
            rem_new = new_lines;
            current_hunk = Some(vec![raw_segment]);
            continue;
        }

        if current_hunk.is_none() {
            if !line.is_empty() {
                header_lines.push(raw_segment);
            }
        } else if line.starts_with("diff --git ") {
            break;
        }
    }

    if let Some(finished) = current_hunk.take() {
        hunks.push(finished);
    }

    let selected = hunks.get(hunk_index)?;
    if header_lines.is_empty() {
        return None;
    }

    let mut out = String::new();
    for segment in &header_lines {
        out.push_str(segment);
        if !segment.ends_with('\n') {
            out.push('\n');
        }
    }
    for segment in selected {
        out.push_str(segment);
        if !segment.ends_with('\n') {
            out.push('\n');
        }
    }
    Some(out)
}

fn parse_diff_git_header(line: &str) -> Option<(Option<String>, Option<String>)> {
    let rest = line.strip_prefix("diff --git ")?;
    // Without renames both sides name the same path, which may contain spaces.
    if let Some(both) = rest.strip_prefix("a/")
        && both.len() % 2 == 1
        && let Some((first, second)) = both.split_at_checked((both.len() - 3) / 2)
        && second.strip_prefix(" b/") == Some(first)
    {
        return Some((Some(first.to_owned()), Some(first.to_owned())));
    }
    let mut parts = split_git_diff_paths(rest)?;
    let second = parts.pop().and_then(|p| normalize_git_path(&p, "b/"));
    let first = parts.pop().and_then(|p| normalize_git_path(&p, "a/"));
    Some((first, second))
}

fn split_git_diff_paths(rest: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut chars = rest.char_indices().peekable();
    while let Some((idx, ch)) = chars.peek().copied() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut quoted = String::new();
            let mut escaped = false;
            for (_, c) in chars.by_ref() {
                if c == '"' && !escaped {
                    break;
                }
                escaped = c == '\\' && !escaped;
                quoted.push(c);
            }
            out.push(unquote(&quoted));
        } else {
            let start = idx;
            let mut end = rest.len();
            for (pos, c) in chars.by_ref() {
                if c.is_whitespace() {
                    end = pos;
                    break;
                }
            }
            out.push(rest[start..end].to_owned());
        }
    }
    if out.len() == 2 { Some(out) } else { None }
}

fn parse_header_path(raw: &str, git_prefix: &str) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    match without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
    {
        Some(quoted) => normalize_git_path(&unquote(quoted), git_prefix),
        None => normalize_git_path(without_ts, git_prefix),
    }
}

/// Reverses the C-style quoting git uses for paths with special characters.
fn unquote(quoted: &str) -> String {
    let mut bytes = Vec::with_capacity(quoted.len());
    let mut rest = quoted.bytes().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let Some(escaped) = rest.next() else {
            break;
        };
        bytes.push(match escaped {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            b'0'..=b'7' => {
                let mut value = u32::from(escaped - b'0');
                for _ in 0..2 {
                    if let Some(digit) = rest.next_if(|byte| matches!(byte, b'0'..=b'7')) {
                        value = value * 8 + u32::from(digit - b'0');
                    }
                }
                value as u8
            }
            other => other,
        });
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn normalize_git_path(raw: &str, git_prefix: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/dev/null" {
        return None;
    }
    Some(
        trimmed
            .strip_prefix(git_prefix)
            .unwrap_or(trimmed)
            .to_owned(),
    )
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    let after_prefix = line.strip_prefix("@@ -")?;
    let end_marker = after_prefix.find(" @@")?;
    let range_spec = &after_prefix[..end_marker];
    let (old_spec, new_spec) = range_spec.split_once(" +")?;
    let (old_start, old_lines) = parse_range(old_spec)?;
    let (new_start, new_lines) = parse_range(new_spec)?;
    Some((old_start, old_lines, new_start, new_lines))
}

fn parse_range(spec: &str) -> Option<(usize, usize)> {
    if let Some((start, count)) = spec.split_once(',') {
        Some((start.parse().ok()?, count.parse().ok()?))
    } else {
        Some((spec.parse().ok()?, 1))
    }
}
