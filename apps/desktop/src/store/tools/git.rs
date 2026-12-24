use lilia_harness::{DiffLine, GitDetailedStatusSnapshot, GitDiffResult, GitStatusSnapshot};
use nana_ui::runtime::view::Store;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitStashEntryRow {
    pub index: usize,
    pub commit: String,
    pub reference: String,
    pub branch: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitLogEntryRow {
    pub hash: String,
    pub short_hash: String,
    pub author_name: String,
    pub timestamp: String,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitWorktreeRow {
    pub path: String,
    pub branch: String,
    pub head: String,
    /// Holds the repository itself, so it cannot be removed.
    pub is_main: bool,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub is_prunable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitConflictEntryRow {
    pub path: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitBranchDetailRow {
    pub name: String,
    pub is_current: bool,
    pub upstream: String,
    pub ahead: usize,
    pub behind: usize,
    pub gone: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitRemoteBranchRow {
    pub name: String,
    pub remote: String,
    pub branch: String,
    pub commit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitStatusEntryRow {
    pub id: String,
    pub bucket: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffLineRow {
    pub id: String,
    pub kind: String,
    pub prefix: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffHunkRow {
    pub id: String,
    pub header: String,
    pub lines: Vec<DiffLineRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffFileRow {
    pub path: String,
    pub is_binary: bool,
    pub hunk_count: usize,
    pub hunks: Vec<DiffHunkRow>,
}

const MAX_GIT_STATUS_ENTRIES: usize = 120;
const MAX_DIFF_FILES: usize = 60;
const MAX_DIFF_LINES_PER_FILE: usize = 200;

pub fn git_status_entries_from_snapshot(snapshot: &GitStatusSnapshot) -> Vec<GitStatusEntryRow> {
    git_status_entries_from_snapshot_with_truncated(snapshot).0
}

pub fn git_status_entries_from_snapshot_with_truncated(
    snapshot: &GitStatusSnapshot,
) -> (Vec<GitStatusEntryRow>, bool) {
    let mut entries = Vec::new();
    let mut truncated = false;
    for (bucket, paths) in [
        ("Staged", &snapshot.staged),
        ("Unstaged", &snapshot.unstaged),
        ("Untracked", &snapshot.untracked),
    ] {
        let prefix = match bucket {
            "Staged" => "staged",
            "Unstaged" => "unstaged",
            _ => "untracked",
        };
        for path in paths {
            if entries.len() >= MAX_GIT_STATUS_ENTRIES {
                truncated = true;
                return (entries, truncated);
            }
            entries.push(GitStatusEntryRow {
                id: format!("{prefix}:{path}"),
                bucket: String::from(bucket),
                path: path.clone(),
            });
        }
    }
    (entries, truncated)
}

pub fn git_status_summary_text(snapshot: &GitStatusSnapshot) -> String {
    if !snapshot.is_git_repo {
        return String::from("非 Git 仓库");
    }
    let branch = snapshot.branch.as_deref().unwrap_or("游离指针");
    format!(
        "分支 {branch} · {} 已暂存 · {} 未暂存 · {} 未跟踪",
        snapshot.staged.len(),
        snapshot.unstaged.len(),
        snapshot.untracked.len()
    )
}

pub fn git_detailed_status_entries_from_snapshot_with_truncated(
    snapshot: &GitDetailedStatusSnapshot,
) -> (Vec<GitStatusEntryRow>, bool) {
    let basic = GitStatusSnapshot {
        branch: snapshot.branch.clone(),
        staged: snapshot.staged.clone(),
        unstaged: snapshot.unstaged.clone(),
        untracked: snapshot.untracked.clone(),
        is_git_repo: snapshot.is_git_repo,
        has_commits: snapshot.has_commits,
    };
    git_status_entries_from_snapshot_with_truncated(&basic)
}

pub fn git_detailed_status_summary_text(snapshot: &GitDetailedStatusSnapshot) -> String {
    if !snapshot.is_git_repo {
        return String::from("非 Git 仓库");
    }
    let branch = snapshot.branch.as_deref().unwrap_or("游离指针");
    let tracking = match (snapshot.ahead, snapshot.behind) {
        (0, 0) => String::new(),
        (a, 0) => format!(" · ↑{a}"),
        (0, b) => format!(" · ↓{b}"),
        (a, b) => format!(" · ↑{a} ↓{b}"),
    };
    let conflict_part = if snapshot.unmerged.is_empty() {
        String::new()
    } else {
        format!(" · {} 冲突", snapshot.unmerged.len())
    };
    format!(
        "分支 {branch}{tracking}{conflict_part} · {} 已暂存 · {} 未暂存 · {} 未跟踪",
        snapshot.staged.len(),
        snapshot.unstaged.len(),
        snapshot.untracked.len()
    )
}

pub fn diff_file_rows_from_result(diff: &GitDiffResult) -> Vec<DiffFileRow> {
    diff_file_rows_from_result_with_truncated(diff).0
}

pub fn diff_file_rows_from_result_with_truncated(diff: &GitDiffResult) -> (Vec<DiffFileRow>, bool) {
    let mut truncated = diff.files.len() > MAX_DIFF_FILES;
    let rows = diff
        .files
        .iter()
        .take(MAX_DIFF_FILES)
        .map(|file| {
            let mut remaining_lines = MAX_DIFF_LINES_PER_FILE;
            let mut hunks = Vec::new();
            for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                if remaining_lines == 0 {
                    truncated = true;
                    break;
                }
                if hunk.lines.len() > remaining_lines {
                    truncated = true;
                }
                let take_count = hunk.lines.len().min(remaining_lines);
                remaining_lines -= take_count;
                let lines = hunk
                    .lines
                    .iter()
                    .take(take_count)
                    .enumerate()
                    .map(|(line_idx, line)| {
                        let (kind, prefix, text) = match line {
                            DiffLine::Context(text) => ("context", " ", text.as_str()),
                            DiffLine::Added(text) => ("added", "+", text.as_str()),
                            DiffLine::Removed(text) => ("removed", "-", text.as_str()),
                        };
                        DiffLineRow {
                            id: format!("{}:{hunk_idx}:{line_idx}", file.path),
                            kind: kind.to_owned(),
                            prefix: prefix.to_owned(),
                            text: text.to_owned(),
                        }
                    })
                    .collect();
                hunks.push(DiffHunkRow {
                    id: format!("{}:{hunk_idx}", file.path),
                    header: hunk.header.clone(),
                    lines,
                });
            }
            DiffFileRow {
                path: file.path.clone(),
                is_binary: file.is_binary,
                hunk_count: hunks.len(),
                hunks,
            }
        })
        .collect();
    (rows, truncated)
}

pub fn parse_unified_diff_to_rows(raw: &str) -> (Vec<DiffFileRow>, bool) {
    let mut files: Vec<DiffFileRow> = Vec::new();
    let mut cur_path = String::new();
    let mut cur_binary = false;
    let mut cur_hunks: Vec<DiffHunkRow> = Vec::new();
    let mut cur_hunk_header = String::new();
    let mut cur_lines: Vec<DiffLineRow> = Vec::new();
    let mut truncated = false;
    let mut total_lines = 0usize;

    let flush_hunk = |path: &str,
                      hunks: &mut Vec<DiffHunkRow>,
                      header: &mut String,
                      lines: &mut Vec<DiffLineRow>| {
        if !header.is_empty() || !lines.is_empty() {
            let idx = hunks.len();
            hunks.push(DiffHunkRow {
                id: format!("{path}:{idx}"),
                header: std::mem::take(header),
                lines: std::mem::take(lines),
            });
        }
    };

    let flush_file = |files: &mut Vec<DiffFileRow>,
                      path: &mut String,
                      binary: &mut bool,
                      hunks: &mut Vec<DiffHunkRow>,
                      header: &mut String,
                      lines: &mut Vec<DiffLineRow>| {
        flush_hunk(path, hunks, header, lines);
        if !path.is_empty() {
            let p = std::mem::take(path);
            let h = std::mem::take(hunks);
            let b = *binary;
            *binary = false;
            files.push(DiffFileRow {
                path: p,
                is_binary: b,
                hunk_count: h.len(),
                hunks: h,
            });
        }
    };

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(
                &mut files,
                &mut cur_path,
                &mut cur_binary,
                &mut cur_hunks,
                &mut cur_hunk_header,
                &mut cur_lines,
            );
            if files.len() >= MAX_DIFF_FILES {
                truncated = true;
                break;
            }
            cur_path = rest
                .split_whitespace()
                .last()
                .map(|s| s.strip_prefix("b/").unwrap_or(s))
                .unwrap_or("unknown")
                .to_owned();
            total_lines = 0;
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            cur_binary = true;
        } else if let Some(p) = line.strip_prefix("+++ b/") {
            if cur_path.is_empty() {
                cur_path = p.to_owned();
            }
        } else if line.starts_with("@@") {
            flush_hunk(
                &cur_path,
                &mut cur_hunks,
                &mut cur_hunk_header,
                &mut cur_lines,
            );
            cur_hunk_header = line.to_owned();
        } else if !cur_hunk_header.is_empty() {
            if total_lines >= MAX_DIFF_LINES_PER_FILE {
                truncated = true;
                continue;
            }
            let hunk_idx = cur_hunks.len();
            let line_idx = cur_lines.len();
            let (kind, prefix, text) = if let Some(t) = line.strip_prefix('+') {
                ("added", "+", t)
            } else if let Some(t) = line.strip_prefix('-') {
                ("removed", "-", t)
            } else {
                let t = line.strip_prefix(' ').unwrap_or(line);
                ("context", " ", t)
            };
            cur_lines.push(DiffLineRow {
                id: format!("{cur_path}:{hunk_idx}:{line_idx}"),
                kind: kind.to_owned(),
                prefix: prefix.to_owned(),
                text: text.to_owned(),
            });
            total_lines += 1;
        }
    }

    if files.len() < MAX_DIFF_FILES {
        flush_file(
            &mut files,
            &mut cur_path,
            &mut cur_binary,
            &mut cur_hunks,
            &mut cur_hunk_header,
            &mut cur_lines,
        );
    }

    (files, truncated)
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitStore {
    pub git_is_repo: bool,
    pub git_has_commits: bool,
    pub git_branch: String,
    pub git_branches: Vec<String>,
    pub new_branch_form_open: bool,
    pub draft_new_branch_name: String,
    pub git_status_summary: String,
    pub git_diff_truncated: bool,
    pub git_entries: Vec<GitStatusEntryRow>,
    pub diff_files: Vec<DiffFileRow>,
    pub diff_view_staged: bool,
    pub staged_diff_truncated: bool,
    pub staged_diff_files: Vec<DiffFileRow>,
    pub untracked_preview_path: String,
    pub untracked_preview_lines: Vec<String>,
    pub untracked_preview_binary: bool,
    pub untracked_preview_truncated: bool,
    pub draft_commit_message: String,
    pub diff_subtab: String,
    pub git_stashes: Vec<GitStashEntryRow>,
    pub git_log_entries: Vec<GitLogEntryRow>,
    pub git_worktrees: Vec<GitWorktreeRow>,
    pub draft_worktree_path: String,
    pub draft_worktree_branch: String,
    pub diff_full_expanded: bool,
    pub git_commit_preview_hash: String,
    pub git_commit_preview_text: String,
    pub git_commit_preview_truncated: bool,
    pub git_upstream: String,
    pub git_ahead: usize,
    pub git_behind: usize,
    pub git_conflicts: Vec<GitConflictEntryRow>,
    pub git_branch_details: Vec<GitBranchDetailRow>,
    pub git_remote_branches: Vec<GitRemoteBranchRow>,
    pub git_commit_amend: bool,
    pub git_commit_generating: bool,
    pub git_stash_preview_ref: String,
    pub git_stash_preview_files: Vec<DiffFileRow>,
    pub git_stash_preview_truncated: bool,
    pub git_worktree_force_remove: bool,
    pub pending_git_confirm_kind: String,
    pub pending_git_confirm_target: String,
    pub pending_git_confirm_commit: String,
    /// The unsaved files the pending removal of a worktree takes away.
    pub pending_git_confirm_unsaved: Vec<String>,
    pub diff_commit_expanded: bool,
}

impl GitStore {
    pub fn initial(git_status_summary: String) -> Self {
        Self {
            git_is_repo: false,
            git_has_commits: false,
            git_branch: String::new(),
            git_branches: Vec::new(),
            new_branch_form_open: false,
            draft_new_branch_name: String::new(),
            git_status_summary,
            git_diff_truncated: false,
            git_entries: Vec::new(),
            diff_files: Vec::new(),
            diff_view_staged: false,
            staged_diff_truncated: false,
            staged_diff_files: Vec::new(),
            untracked_preview_path: String::new(),
            untracked_preview_lines: Vec::new(),
            untracked_preview_binary: false,
            untracked_preview_truncated: false,
            draft_commit_message: String::new(),
            diff_subtab: String::from("changes"),
            git_stashes: Vec::new(),
            git_log_entries: Vec::new(),
            git_worktrees: Vec::new(),
            draft_worktree_path: String::new(),
            draft_worktree_branch: String::new(),
            diff_full_expanded: false,
            git_commit_preview_hash: String::new(),
            git_commit_preview_text: String::new(),
            git_commit_preview_truncated: false,
            git_upstream: String::new(),
            git_ahead: 0,
            git_behind: 0,
            git_conflicts: Vec::new(),
            git_branch_details: Vec::new(),
            git_remote_branches: Vec::new(),
            git_commit_amend: false,
            git_commit_generating: false,
            git_stash_preview_ref: String::new(),
            git_stash_preview_files: Vec::new(),
            git_stash_preview_truncated: false,
            git_worktree_force_remove: false,
            pending_git_confirm_kind: String::new(),
            pending_git_confirm_target: String::new(),
            pending_git_confirm_commit: String::new(),
            pending_git_confirm_unsaved: Vec::new(),
            diff_commit_expanded: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lilia_harness::{DiffFile, DiffHunk};

    #[test]
    fn git_status_and_diff_truncation_flags_are_reported_honestly() {
        let mut snapshot = GitStatusSnapshot {
            is_git_repo: true,
            has_commits: true,
            branch: Some(String::from("main")),
            staged: Vec::new(),
            unstaged: Vec::new(),
            untracked: Vec::new(),
        };
        for i in 0..(MAX_GIT_STATUS_ENTRIES + 5) {
            snapshot.untracked.push(format!("file_{i}.txt"));
        }
        let (entries, entries_truncated) =
            git_status_entries_from_snapshot_with_truncated(&snapshot);
        assert_eq!(entries.len(), MAX_GIT_STATUS_ENTRIES);
        assert!(entries_truncated);

        let lines = (0..(MAX_DIFF_LINES_PER_FILE + 10))
            .map(|i| DiffLine::Added(format!("line {i}")))
            .collect();
        let diff = GitDiffResult {
            is_git_repo: true,
            raw_diff: String::new(),
            truncated: false,
            files: vec![DiffFile {
                old_path: None,
                new_path: Some(String::from("big.rs")),
                path: String::from("big.rs"),
                is_binary: false,
                hunks: vec![DiffHunk {
                    header: String::from("@@ -0,0 +1,210 @@"),
                    old_start: 0,
                    old_lines: 0,
                    new_start: 1,
                    new_lines: MAX_DIFF_LINES_PER_FILE + 10,
                    lines,
                }],
            }],
        };
        let (diff_rows, diff_truncated) = diff_file_rows_from_result_with_truncated(&diff);
        assert_eq!(diff_rows.len(), 1);
        assert_eq!(diff_rows[0].hunks[0].lines.len(), MAX_DIFF_LINES_PER_FILE);
        assert!(diff_truncated);
    }
}
