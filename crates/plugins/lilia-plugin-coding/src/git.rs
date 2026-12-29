use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use lilia_platform::git_read::{PLAIN_PATCH, READABLE_OUTPUT, read_only_git};
use lilia_platform::process_tree::ProcessTreeGuard;
use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};
use serde::{Deserialize, Serialize};

use crate::CodingError;
use crate::credentials::conceal;
use crate::diff::{DiffFile, ShownHunk, extract_single_hunk_patch_from_raw, parse_unified_diff};
use crate::integration::resolve_commit;

/// Default byte cap for unified diff output (256 KiB).
pub const DEFAULT_MAX_DIFF_BYTES: usize = 256 * 1024;
/// Default byte cap for structured git metadata commands (1 MiB).
pub const DEFAULT_MAX_GIT_OUTPUT_BYTES: usize = 1024 * 1024;
/// Default execution timeout for local git commands (30s).
/// Hooks may lint or test. Stopping git while one runs leaves `index.lock` behind.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(600);
/// Stopping git halfway leaves a worktree that can neither be used nor removed.
const WORKTREE_TIMEOUT: Duration = Duration::from_secs(600);
pub const DEFAULT_GIT_TIMEOUT_MS: u64 = 30_000;
/// Default execution timeout for network git commands (`fetch`/`pull`/`push`, 60s).
pub const DEFAULT_GIT_NETWORK_TIMEOUT_MS: u64 = 60_000;

/// Snapshot of git working tree and index status inside a workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusSnapshot {
    pub branch: Option<String>,
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
    pub untracked: Vec<String>,
    pub is_git_repo: bool,
    pub has_commits: bool,
}

/// Unmerged/conflicted path entry with two-letter git porcelain status code (e.g. `UU`, `AA`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusEntry {
    pub path: String,
    pub status: String,
}

/// Rich git status snapshot including unmerged conflict entries and ahead/behind tracking counts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDetailedStatusSnapshot {
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
    pub untracked: Vec<String>,
    pub unmerged: Vec<GitStatusEntry>,
    pub is_git_repo: bool,
    pub has_commits: bool,
}

/// Conflict resolution side for [`git_resolve_conflict`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitConflictSide {
    Ours,
    Theirs,
}

/// Bounded unified diff result paired with structured [`DiffFile`] entries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiffResult {
    pub is_git_repo: bool,
    pub files: Vec<DiffFile>,
    pub raw_diff: String,
    pub truncated: bool,
}

/// Single git worktree entry reported by `git worktree list --porcelain`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: String,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub is_prunable: bool,
}

/// Result of creating an isolated git worktree via [`git_worktree_add`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitWorktreeCreated {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head_commit: String,
}

/// Result of creating a git commit inside a workspace repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitResult {
    pub commit_hash: String,
    pub summary: String,
}

/// Summary of a local git branch returned by [`git_list_branches`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchInfo {
    pub name: String,
    pub is_current: bool,
    pub upstream: Option<String>,
}

/// Detailed local branch summary including ahead/behind tracking counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchDetail {
    pub name: String,
    pub is_current: bool,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub gone: bool,
}

/// Summary of a remote tracking branch returned by [`git_list_remote_branches`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRemoteBranchInfo {
    pub name: String,
    pub remote: String,
    pub branch: String,
    pub commit: String,
}

/// Result of a git remote transfer command (`fetch`, `pull`, `push`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitTransferResult {
    pub operation: String,
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub summary: String,
    pub status: GitStatusSnapshot,
}

/// Single entry in `git stash list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStashEntry {
    pub index: usize,
    pub commit: String,
    pub reference: String,
    pub branch: Option<String>,
    pub message: String,
}

/// Single commit entry returned by [`git_log`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLogEntry {
    pub hash: String,
    pub short_hash: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: String,
    pub subject: String,
}

pub(crate) struct BoundedProcessOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stdout_truncated: bool,
    pub(crate) stderr: Vec<u8>,
}

/// Inspects git status inside `sandbox.root()` using direct `Command::new("git")`.
pub fn git_status(sandbox: &WorkspaceSandbox) -> Result<GitStatusSnapshot, CodingError> {
    let output = read_git(
        sandbox,
        &["status", "--porcelain=v1", "-b", "-uall", "-z"],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if is_not_git_repo_error(&stderr) {
            return Ok(GitStatusSnapshot {
                is_git_repo: false,
                ..Default::default()
            });
        }
        return Err(CodingError::GitFailed {
            command: "git status --porcelain=v1 -b -z".to_owned(),
            code: output.status.code(),
            stderr,
        });
    }

    if output.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
        });
    }

    Ok(parse_git_status_porcelain_z(&output.stdout))
}

/// Inspects detailed git status (including `unmerged` conflicts, `upstream`, `ahead`, and `behind`
/// via `git status --porcelain=v2 --branch -z`) inside `sandbox.root()`.
pub fn git_status_detailed(
    sandbox: &WorkspaceSandbox,
) -> Result<GitDetailedStatusSnapshot, CodingError> {
    let output = read_git(
        sandbox,
        &["status", "--porcelain=v2", "--branch", "-uall", "-z"],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if is_not_git_repo_error(&stderr) {
            return Ok(GitDetailedStatusSnapshot {
                is_git_repo: false,
                ..Default::default()
            });
        }
        return Err(CodingError::GitFailed {
            command: "git status --porcelain=v2 --branch -z".to_owned(),
            code: output.status.code(),
            stderr,
        });
    }

    if output.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
        });
    }

    Ok(parse_git_status_porcelain_v2_z(&output.stdout))
}

/// Collects a bounded unified diff (staged + unstaged against `HEAD`, or cached + working tree
/// on an unborn branch) inside `sandbox.root()`.
pub fn git_diff(sandbox: &WorkspaceSandbox) -> Result<GitDiffResult, CodingError> {
    git_diff_bounded(sandbox, DEFAULT_MAX_DIFF_BYTES)
}

/// Paths under `sandbox.root()` that differ from the last commit, relative to it. Unlike the paths
/// of [`git_status`], they do not depend on where the repository starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UncommittedPaths {
    pub tracked: BTreeSet<String>,
    pub untracked: BTreeSet<String>,
}

/// Empty outside a repository.
pub fn git_uncommitted_paths(sandbox: &WorkspaceSandbox) -> Result<UncommittedPaths, CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Ok(UncommittedPaths::default());
    }
    let list = |args: &[&str]| -> Result<BTreeSet<String>, CodingError> {
        let output = read_git(sandbox, args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
        if output.stdout_truncated {
            return Err(CodingError::OutputTooLarge {
                limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
            });
        }
        check_git_success(&output, args.first().copied().unwrap_or("git"))?;
        Ok(output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect())
    };
    let head = read_git(sandbox, &["rev-parse", "--verify", "--quiet", "HEAD"], 4096)?;
    Ok(UncommittedPaths {
        tracked: if head.status.success() {
            list(&[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--relative",
                "HEAD",
                "--",
            ])?
        } else {
            list(&["ls-files", "-z"])?
        },
        untracked: list(&["ls-files", "--others", "--exclude-standard", "-z"])?,
    })
}

/// Tracked files that differ between `commit` and the current files under `sandbox.root()`, with
/// paths relative to it. A rename shows as a deletion and an addition.
pub fn git_diff_since(
    sandbox: &WorkspaceSandbox,
    commit: &str,
    max_bytes: usize,
) -> Result<GitDiffResult, CodingError> {
    ensure_git_repo(sandbox)?;
    if commit.is_empty() || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(CodingError::InvalidInput("not a commit id".into()));
    }
    let output = read_git(
        sandbox,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            "--relative",
            commit,
            "--",
        ],
        max_bytes,
    )?;
    if !output.stdout_truncated {
        check_git_success(&output, "git diff")?;
    }
    let raw_diff = String::from_utf8_lossy(&output.stdout).into_owned();
    Ok(GitDiffResult {
        is_git_repo: true,
        files: parse_unified_diff(&raw_diff),
        raw_diff,
        truncated: output.stdout_truncated,
    })
}

/// Collects a unified diff capped at `max_bytes` inside `sandbox.root()`.
pub fn git_diff_bounded(
    sandbox: &WorkspaceSandbox,
    max_bytes: usize,
) -> Result<GitDiffResult, CodingError> {
    if max_bytes == 0 {
        return Err(CodingError::InvalidInput(
            "max_bytes must be greater than zero".into(),
        ));
    }

    if !is_inside_work_tree(sandbox)? {
        return Ok(GitDiffResult {
            is_git_repo: false,
            files: Vec::new(),
            raw_diff: String::new(),
            truncated: false,
        });
    }

    let head_check = read_git(sandbox, &["rev-parse", "--verify", "--quiet", "HEAD"], 4096)?;

    let (mut raw_bytes, truncated) = if head_check.status.success() {
        let diff_out = read_git(
            sandbox,
            &["diff", "--no-color", "--no-ext-diff", "HEAD"],
            max_bytes,
        )?;
        if !diff_out.status.success() && !diff_out.stdout_truncated {
            return Err(CodingError::GitFailed {
                command: "git diff --no-color --no-ext-diff HEAD".to_owned(),
                code: diff_out.status.code(),
                stderr: String::from_utf8_lossy(&diff_out.stderr).trim().to_owned(),
            });
        }
        (diff_out.stdout, diff_out.stdout_truncated)
    } else {
        // Unborn branch (no commits yet): combine staged (`--cached`) and unstaged diffs.
        let cached = read_git(
            sandbox,
            &["diff", "--no-color", "--no-ext-diff", "--cached"],
            max_bytes,
        )?;
        if !cached.status.success() && !cached.stdout_truncated {
            return Err(CodingError::GitFailed {
                command: "git diff --no-color --no-ext-diff --cached".to_owned(),
                code: cached.status.code(),
                stderr: String::from_utf8_lossy(&cached.stderr).trim().to_owned(),
            });
        }
        let mut combined = cached.stdout;
        let mut was_truncated = cached.stdout_truncated;
        if !was_truncated {
            let remaining = max_bytes.saturating_sub(combined.len());
            if remaining > 0 {
                let unstaged =
                    read_git(sandbox, &["diff", "--no-color", "--no-ext-diff"], remaining)?;
                if !unstaged.status.success() && !unstaged.stdout_truncated {
                    return Err(CodingError::GitFailed {
                        command: "git diff --no-color --no-ext-diff".to_owned(),
                        code: unstaged.status.code(),
                        stderr: String::from_utf8_lossy(&unstaged.stderr).trim().to_owned(),
                    });
                }
                combined.extend_from_slice(&unstaged.stdout);
                was_truncated = unstaged.stdout_truncated;
            } else {
                was_truncated = true;
            }
        }
        (combined, was_truncated)
    };

    if truncated {
        trim_incomplete_utf8_tail(&mut raw_bytes);
    }

    let raw_diff = String::from_utf8_lossy(&raw_bytes).into_owned();
    let files = parse_unified_diff(&raw_diff);

    Ok(GitDiffResult {
        is_git_repo: true,
        files,
        raw_diff,
        truncated,
    })
}

/// Lists git worktrees associated with `sandbox.root()`.
pub fn git_worktree_list(sandbox: &WorkspaceSandbox) -> Result<Vec<WorktreeInfo>, CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Ok(Vec::new());
    }

    let output = read_git(
        sandbox,
        &["worktree", "list", "--porcelain"],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if is_not_git_repo_error(&stderr) {
            return Ok(Vec::new());
        }
        return Err(CodingError::GitFailed {
            command: "git worktree list --porcelain".to_owned(),
            code: output.status.code(),
            stderr,
        });
    }

    if output.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
        });
    }

    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_worktree_porcelain(&text))
}

/// Creates a new isolated git worktree at `worktree_path` from `HEAD`.
///
/// When `branch_name` is `Some(name)`, creates and checks out a new branch (`git worktree add -b`).
/// When `branch_name` is `None`, creates a detached `HEAD` worktree (`git worktree add --detach`).
pub fn git_worktree_add(
    sandbox: &WorkspaceSandbox,
    worktree_path: &Path,
    branch_name: Option<&str>,
) -> Result<GitWorktreeCreated, CodingError> {
    git_worktree_add_internal(sandbox, None, worktree_path, branch_name, "HEAD")
}

/// Creates a detached git worktree at `worktree_path` from `commit`.
pub fn git_worktree_add_at(
    sandbox: &WorkspaceSandbox,
    worktree_path: &Path,
    commit: &str,
) -> Result<GitWorktreeCreated, CodingError> {
    if commit.is_empty() || !commit.chars().all(|digit| digit.is_ascii_hexdigit()) {
        return Err(CodingError::InvalidInput(format!(
            "`{commit}` is not a commit"
        )));
    }
    git_worktree_add_internal(sandbox, None, worktree_path, None, commit)
}

/// Creates a new isolated git worktree at `worktree_path` under an explicit `approved_root`.
pub fn git_worktree_add_under(
    sandbox: &WorkspaceSandbox,
    approved_root: &Path,
    worktree_path: &Path,
    branch_name: Option<&str>,
) -> Result<GitWorktreeCreated, CodingError> {
    git_worktree_add_internal(
        sandbox,
        Some(approved_root),
        worktree_path,
        branch_name,
        "HEAD",
    )
}

fn git_worktree_add_internal(
    sandbox: &WorkspaceSandbox,
    approved_root: Option<&Path>,
    worktree_path: &Path,
    branch_name: Option<&str>,
    start: &str,
) -> Result<GitWorktreeCreated, CodingError> {
    ensure_git_repo(sandbox)?;
    let clean_path = resolve_worktree_path_with_root(sandbox, worktree_path, approved_root, false)?;
    if let Ok(canon) = std::fs::canonicalize(&clean_path)
        && canon == sandbox.root()
    {
        return Err(CodingError::InvalidInput(
            "worktree path cannot be the main workspace root".into(),
        ));
    }
    let validated_branch = match branch_name {
        Some(raw) => Some(validate_branch_name(raw)?),
        None => None,
    };

    if let Some(parent) = clean_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let mut args: Vec<OsString> = vec![OsString::from("worktree"), OsString::from("add")];
    let cmd_label = if let Some(ref branch) = validated_branch {
        let local_ref = format!("refs/heads/{branch}");
        let branch_exists = read_git(
            sandbox,
            &["show-ref", "--verify", "--quiet", local_ref.as_str()],
            1024,
        )?
        .status
        .success();
        if branch_exists {
            args.push(clean_path.as_os_str().to_os_string());
            args.push(OsString::from(branch));
            format!("git worktree add {} {branch}", clean_path.display())
        } else {
            args.push(OsString::from("-b"));
            args.push(OsString::from(branch));
            args.push(clean_path.as_os_str().to_os_string());
            args.push(OsString::from(start));
            format!("git worktree add -b {branch} {}", clean_path.display())
        }
    } else {
        args.push(OsString::from("--detach"));
        args.push(clean_path.as_os_str().to_os_string());
        args.push(OsString::from(start));
        format!("git worktree add --detach {}", clean_path.display())
    };

    let output = run_git_on_worktree(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, &cmd_label)?;

    let wt_sandbox = WorkspaceSandbox::new(&clean_path)?;
    let head = read_git(&wt_sandbox, &["rev-parse", "HEAD"], 1024)?;
    check_git_success(&head, "git rev-parse HEAD")?;
    let head_commit = String::from_utf8_lossy(&head.stdout).trim().to_owned();

    Ok(GitWorktreeCreated {
        path: clean_path,
        branch: validated_branch,
        head_commit,
    })
}

/// Removes a linked git worktree at `worktree_path`. Other worktrees stay registered, also when their
/// directory cannot be found right now, for example on a disk that is not mounted.
pub fn git_worktree_remove(
    sandbox: &WorkspaceSandbox,
    worktree_path: &Path,
    force: bool,
) -> Result<(), CodingError> {
    git_worktree_remove_internal(sandbox, None, worktree_path, force)
}

/// Removes a linked git worktree at `worktree_path` confined to `sandbox` or `approved_root`.
pub fn git_worktree_remove_under(
    sandbox: &WorkspaceSandbox,
    approved_root: &Path,
    worktree_path: &Path,
    force: bool,
) -> Result<(), CodingError> {
    git_worktree_remove_internal(sandbox, Some(approved_root), worktree_path, force)
}

fn git_worktree_remove_internal(
    sandbox: &WorkspaceSandbox,
    approved_root: Option<&Path>,
    worktree_path: &Path,
    force: bool,
) -> Result<(), CodingError> {
    ensure_git_repo(sandbox)?;
    let clean_path = resolve_worktree_path_with_root(sandbox, worktree_path, approved_root, true)?;

    if let Ok(canon) = std::fs::canonicalize(&clean_path)
        && canon == sandbox.root()
    {
        return Err(CodingError::InvalidInput(
            "cannot remove the main workspace worktree".into(),
        ));
    }

    let mut args: Vec<OsString> = vec![OsString::from("worktree"), OsString::from("remove")];
    if force {
        args.push(OsString::from("--force"));
    }
    args.push(clean_path.as_os_str().to_os_string());

    let cmd_label = if force {
        format!("git worktree remove --force {}", clean_path.display())
    } else {
        format!("git worktree remove {}", clean_path.display())
    };

    let output = run_git_on_worktree(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, &cmd_label)
}

/// Collects a bounded unified diff for staged (index vs `HEAD`) changes.
pub fn git_diff_staged(
    sandbox: &WorkspaceSandbox,
    max_bytes: usize,
) -> Result<GitDiffResult, CodingError> {
    git_diff_with_args(
        sandbox,
        &["diff", "--no-color", "--no-ext-diff", "--cached"],
        max_bytes,
    )
}

/// Collects a bounded unified diff for unstaged (working tree vs index) changes.
pub fn git_diff_unstaged(
    sandbox: &WorkspaceSandbox,
    max_bytes: usize,
) -> Result<GitDiffResult, CodingError> {
    git_diff_with_args(sandbox, &["diff", "--no-color", "--no-ext-diff"], max_bytes)
}

/// Stages a single file inside `sandbox` (`git add -- <path>`).
pub fn git_stage_file(
    sandbox: &WorkspaceSandbox,
    path: &str,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let output = run_git_bounded(sandbox, &["add", "--", &rel], DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, &format!("git add -- {rel}"))?;
    git_status(sandbox)
}

/// Unstages a single file inside `sandbox` (`git reset HEAD -- <path>`, or `git rm --cached` on unborn HEAD).
pub fn git_unstage_file(
    sandbox: &WorkspaceSandbox,
    path: &str,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let has_head = read_git(sandbox, &["rev-parse", "--verify", "--quiet", "HEAD"], 4096)?
        .status
        .success();
    let (args, cmd_label) = if has_head {
        (
            vec!["reset", "HEAD", "--", rel.as_str()],
            format!("git reset HEAD -- {rel}"),
        )
    } else {
        (
            vec!["rm", "--cached", "--", rel.as_str()],
            format!("git rm --cached -- {rel}"),
        )
    };
    let output = run_git_bounded(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, &cmd_label)?;
    git_status(sandbox)
}

/// Discards working-tree modifications for a tracked file (`git checkout -- <path>`) or removes an
/// untracked file inside `sandbox`.
pub fn git_discard_file(
    sandbox: &WorkspaceSandbox,
    path: &str,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let tracked = read_git(sandbox, &["ls-files", "--error-unmatch", "--", &rel], 4096)?
        .status
        .success();

    if tracked {
        let output = run_git_bounded(
            sandbox,
            &["checkout", "--", &rel],
            DEFAULT_MAX_GIT_OUTPUT_BYTES,
        )?;
        check_git_success(&output, &format!("git checkout -- {rel}"))?;
    } else {
        let resolved = sandbox.resolve_existing(&rel)?;
        if resolved.is_file() {
            std::fs::remove_file(&resolved)?;
        } else {
            return Err(CodingError::InvalidInput(format!(
                "cannot discard non-file untracked path `{rel}`"
            )));
        }
    }
    git_status(sandbox)
}

/// Stages a single unstaged hunk (`hunk_index`, 0-based) for `path` using `git apply --cached`.
pub fn git_stage_hunk(
    sandbox: &WorkspaceSandbox,
    path: &str,
    hunk: &ShownHunk,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let patch = extract_file_hunk_patch(sandbox, &rel, false, hunk)?;
    let output = run_git_with_stdin(
        sandbox,
        &["apply", "--cached", "--whitespace=nowarn", "-"],
        patch.as_bytes(),
    )?;
    check_git_success(&output, &format!("git apply --cached (hunk of {rel})"))?;
    git_status(sandbox)
}

/// Unstages a single staged hunk (`hunk_index`, 0-based) for `path` using `git apply --cached -R`.
pub fn git_unstage_hunk(
    sandbox: &WorkspaceSandbox,
    path: &str,
    hunk: &ShownHunk,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let patch = extract_file_hunk_patch(sandbox, &rel, true, hunk)?;
    let output = run_git_with_stdin(
        sandbox,
        &["apply", "--cached", "-R", "--whitespace=nowarn", "-"],
        patch.as_bytes(),
    )?;
    check_git_success(&output, &format!("git apply --cached -R (hunk of {rel})"))?;
    git_status(sandbox)
}

/// Reverts a single unstaged working-tree hunk (`hunk_index`, 0-based) for `path` using `git apply -R`.
pub fn git_revert_hunk(
    sandbox: &WorkspaceSandbox,
    path: &str,
    hunk: &ShownHunk,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let patch = extract_file_hunk_patch(sandbox, &rel, false, hunk)?;
    let output = run_git_with_stdin(
        sandbox,
        &["apply", "-R", "--whitespace=nowarn", "-"],
        patch.as_bytes(),
    )?;
    check_git_success(&output, &format!("git apply -R (hunk of {rel})"))?;
    git_status(sandbox)
}

/// Creates a git commit with `message` for currently staged changes in `sandbox`.
pub fn git_commit(
    sandbox: &WorkspaceSandbox,
    message: &str,
) -> Result<GitCommitResult, CodingError> {
    git_commit_with_options(sandbox, message, false)
}

/// Creates a git commit (or amends the current `HEAD` commit when `amend == true`) for
/// currently staged changes in `sandbox`.
pub fn git_commit_with_options(
    sandbox: &WorkspaceSandbox,
    message: &str,
    amend: bool,
) -> Result<GitCommitResult, CodingError> {
    ensure_git_repo(sandbox)?;
    let trimmed = message.trim();
    if !amend && trimmed.is_empty() {
        return Err(CodingError::InvalidInput(
            "commit message must not be empty".into(),
        ));
    }
    let mut args: Vec<&str> = vec!["commit"];
    if amend {
        args.push("--amend");
    }
    if trimmed.is_empty() {
        args.push("--no-edit");
    } else {
        args.push("-m");
        args.push(trimmed);
    }
    let output =
        run_git_bounded_with_timeout(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES, COMMIT_TIMEOUT)?;
    check_git_success(
        &output,
        if amend {
            "git commit --amend"
        } else {
            "git commit"
        },
    )?;
    let head = read_git(sandbox, &["rev-parse", "HEAD"], 1024)?;
    check_git_success(&head, "git rev-parse HEAD")?;
    let commit_hash = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    let summary = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_owned();
    Ok(GitCommitResult {
        commit_hash,
        summary,
    })
}

/// Commits the current content of `paths` only. Whatever else is staged stays staged and stays out
/// of the commit, and a rejected commit leaves the index as it was.
pub fn git_commit_paths(
    sandbox: &WorkspaceSandbox,
    paths: &[String],
    message: &str,
) -> Result<GitCommitResult, CodingError> {
    ensure_git_repo(sandbox)?;
    let message = message.trim();
    if message.is_empty() {
        return Err(CodingError::InvalidInput(
            "commit message must not be empty".into(),
        ));
    }
    if paths.is_empty() {
        return Err(CodingError::InvalidInput("no files to commit".into()));
    }
    let mut paths = paths
        .iter()
        .map(|path| normalize_git_entry_path(sandbox, path))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let run = |args: &[&str], paths: &BTreeSet<String>| {
        // Reading the paths from stdin avoids command line length limits.
        let mut args = args.to_vec();
        args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        run_git_with_stdin_timeout(sandbox, &args, &input, COMMIT_TIMEOUT)
    };

    let listed = read_git(sandbox, &["ls-files", "-z"], 64 * 1024 * 1024)?;
    check_git_success(&listed, "git ls-files")?;
    let tracked: BTreeSet<&[u8]> = listed.stdout.split(|byte| *byte == 0).collect();
    let on_disk = |path: &String| sandbox.root().join(path).symlink_metadata().is_ok();
    let (new_files, removed): (BTreeSet<String>, BTreeSet<String>) = paths
        .iter()
        .filter(|path| !tracked.contains(path.as_bytes()))
        .cloned()
        .partition(on_disk);
    // A deletion that is already staged is only known to the last commit.
    if !removed.is_empty() {
        let head = read_git(
            sandbox,
            &["ls-tree", "-r", "-z", "--name-only", "HEAD"],
            64 * 1024 * 1024,
        )?;
        let committed: BTreeSet<&[u8]> = head.stdout.split(|byte| *byte == 0).collect();
        paths.retain(|path| !removed.contains(path) || committed.contains(path.as_bytes()));
    }
    if paths.is_empty() {
        return Err(CodingError::InvalidInput("no files to commit".into()));
    }
    // `commit --only` accepts new files only once the index knows them.
    if !new_files.is_empty() {
        let added = run(
            &["--literal-pathspecs", "add", "--intent-to-add"],
            &new_files,
        )?;
        check_git_success(&added, "git add")?;
    }
    let committed = run(
        &["--literal-pathspecs", "commit", "--only", "-m", message],
        &paths,
    )
    .and_then(|output| check_git_success(&output, "git commit").map(|()| output));
    if committed.is_err() && !new_files.is_empty() {
        let _ = run(&["--literal-pathspecs", "reset", "-q"], &new_files);
    }
    let committed = committed?;
    let head = read_git(sandbox, &["rev-parse", "HEAD"], 1024)?;
    check_git_success(&head, "git rev-parse HEAD")?;
    Ok(GitCommitResult {
        commit_hash: String::from_utf8_lossy(&head.stdout).trim().to_owned(),
        summary: String::from_utf8_lossy(&committed.stdout)
            .lines()
            .next()
            .unwrap_or(message)
            .trim()
            .to_owned(),
    })
}

/// Stages all working-tree changes (modified, deleted, and untracked) inside `sandbox` (`git add -A`).
pub fn git_stage_all(sandbox: &WorkspaceSandbox) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let output = run_git_bounded(sandbox, &["add", "-A"], DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, "git add -A")?;
    git_status(sandbox)
}

/// Unstages all staged changes inside `sandbox` (`git reset HEAD`, or `git rm -r --cached .` on unborn HEAD).
pub fn git_unstage_all(sandbox: &WorkspaceSandbox) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let has_head = read_git(sandbox, &["rev-parse", "--verify", "--quiet", "HEAD"], 4096)?
        .status
        .success();
    if has_head {
        let output = run_git_bounded(sandbox, &["reset", "HEAD"], DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
        check_git_success(&output, "git reset HEAD")?;
    } else {
        let status = git_status(sandbox)?;
        if !status.staged.is_empty() {
            let output = run_git_bounded(
                sandbox,
                &["rm", "-r", "--cached", "--", "."],
                DEFAULT_MAX_GIT_OUTPUT_BYTES,
            )?;
            check_git_success(&output, "git rm -r --cached -- .")?;
        }
    }
    git_status(sandbox)
}

/// Lists local git branches in `sandbox` with current-branch and upstream tracking metadata.
pub fn git_list_branches(sandbox: &WorkspaceSandbox) -> Result<Vec<GitBranchInfo>, CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Ok(Vec::new());
    }
    let output = read_git(
        sandbox,
        &[
            "for-each-ref",
            "--format=%(HEAD)\t%(refname:short)\t%(upstream:short)",
            "refs/heads",
        ],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&output, "git for-each-ref refs/heads")?;
    if output.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut branches = Vec::new();
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let head = parts.next().unwrap_or_default().trim();
        let name = parts.next().unwrap_or_default().trim();
        let upstream = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if !name.is_empty() {
            branches.push(GitBranchInfo {
                name: name.to_owned(),
                is_current: head == "*",
                upstream,
            });
        }
    }
    Ok(branches)
}

/// Lists local git branches with upstream tracking and ahead/behind counts parsed from
/// `%(upstream:track)` without stripping `[ahead N, behind M]`.
pub fn git_list_branch_details(
    sandbox: &WorkspaceSandbox,
) -> Result<Vec<GitBranchDetail>, CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Ok(Vec::new());
    }
    let output = read_git(
        sandbox,
        &[
            "for-each-ref",
            "--format=%(HEAD)\t%(refname:short)\t%(upstream:short)\t%(upstream:track)",
            "refs/heads",
        ],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&output, "git for-each-ref refs/heads (track)")?;
    if output.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut branches = Vec::new();
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(4, '\t');
        let head = parts.next().unwrap_or_default().trim();
        let name = parts.next().unwrap_or_default().trim();
        let upstream = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let track = parts.next().unwrap_or_default().trim();
        let (ahead, behind, gone) = parse_track_counts(track);
        if !name.is_empty() {
            branches.push(GitBranchDetail {
                name: name.to_owned(),
                is_current: head == "*",
                upstream,
                ahead,
                behind,
                gone,
            });
        }
    }
    Ok(branches)
}

/// Deletes a local git branch (`git branch -d` or `-D` when `force == true`).
pub fn git_branch_delete(
    sandbox: &WorkspaceSandbox,
    branch: &str,
    force: bool,
) -> Result<Vec<GitBranchInfo>, CodingError> {
    ensure_git_repo(sandbox)?;
    let trimmed = validate_branch_name(branch)?;
    let flag = if force { "-D" } else { "-d" };
    let output = run_git_bounded(
        sandbox,
        &["branch", flag, trimmed.as_str()],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&output, &format!("git branch {flag} {trimmed}"))?;
    git_list_branches(sandbox)
}

/// The remote to publish to: `origin`, or the only one there is.
pub fn git_default_remote(sandbox: &WorkspaceSandbox) -> Result<Option<String>, CodingError> {
    Ok(default_remote(&git_remotes(sandbox)?).map(str::to_owned))
}

fn default_remote(remotes: &[String]) -> Option<&str> {
    match remotes {
        [only] => Some(only),
        names => names
            .iter()
            .map(String::as_str)
            .find(|name| *name == "origin"),
    }
}

fn git_remotes(sandbox: &WorkspaceSandbox) -> Result<Vec<String>, CodingError> {
    let output = read_git(sandbox, &["remote"], DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, "git remote")?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Lists remote tracking branches (optionally filtered to `remote`) excluding `*/HEAD`.
pub fn git_list_remote_branches(
    sandbox: &WorkspaceSandbox,
    remote: Option<&str>,
) -> Result<Vec<GitRemoteBranchInfo>, CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Ok(Vec::new());
    }
    let validated_remote = match remote.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => Some(validate_remote_name(r)?),
        None => None,
    };
    let ref_prefix = match &validated_remote {
        Some(r) => format!("refs/remotes/{r}"),
        None => "refs/remotes".to_owned(),
    };
    let output = read_git(
        sandbox,
        &[
            "for-each-ref",
            "--format=%(refname:short)\t%(objectname:short)\t%(symref)",
            ref_prefix.as_str(),
        ],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&output, &format!("git for-each-ref {ref_prefix}"))?;
    if output.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let full_name = parts.next().unwrap_or_default().trim();
        let commit = parts.next().unwrap_or_default().trim();
        let symref = parts.next().unwrap_or_default().trim();
        if full_name.is_empty() || !symref.is_empty() || full_name.ends_with("/HEAD") {
            continue;
        }
        let Some((rem, br)) = full_name.split_once('/') else {
            continue;
        };
        out.push(GitRemoteBranchInfo {
            name: full_name.to_owned(),
            remote: rem.to_owned(),
            branch: br.to_owned(),
            commit: commit.to_owned(),
        });
    }
    Ok(out)
}

/// Resolves a merge/rebase conflict on `path` by checking out `ours` or `theirs` and staging it.
pub fn git_resolve_conflict(
    sandbox: &WorkspaceSandbox,
    path: &str,
    side: GitConflictSide,
) -> Result<GitDetailedStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let side_flag = match side {
        GitConflictSide::Ours => "--ours",
        GitConflictSide::Theirs => "--theirs",
    };
    let checkout_out = run_git_bounded(
        sandbox,
        &["checkout", side_flag, "--", rel.as_str()],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    if !checkout_out.status.success() {
        let stderr = String::from_utf8_lossy(&checkout_out.stderr)
            .trim()
            .to_owned();
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("does not have our version")
            || lower.contains("does not have their version")
        {
            let rm_out = run_git_bounded(
                sandbox,
                &["rm", "-f", "--", rel.as_str()],
                DEFAULT_MAX_GIT_OUTPUT_BYTES,
            )?;
            check_git_success(&rm_out, &format!("git rm -f -- {rel}"))?;
            return git_status_detailed(sandbox);
        }
        return Err(CodingError::GitFailed {
            command: format!("git checkout {side_flag} -- {rel}"),
            code: checkout_out.status.code(),
            stderr,
        });
    }
    let add_out = run_git_bounded(
        sandbox,
        &["add", "--", rel.as_str()],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&add_out, &format!("git add -- {rel}"))?;
    git_status_detailed(sandbox)
}

/// Aborts an in-progress git merge (`git merge --abort`).
pub fn git_merge_abort(
    sandbox: &WorkspaceSandbox,
) -> Result<GitDetailedStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let output = run_git_bounded(sandbox, &["merge", "--abort"], DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, "git merge --abort")?;
    git_status_detailed(sandbox)
}

/// Continues an in-progress git rebase non-interactively (`GIT_EDITOR=: git -c core.editor=: rebase --continue`).
pub fn git_rebase_continue(
    sandbox: &WorkspaceSandbox,
) -> Result<GitDetailedStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let output = run_git_bounded_with_env(
        sandbox,
        &["-c", "core.editor=:", "rebase", "--continue"],
        &[("GIT_EDITOR", ":")],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&output, "git rebase --continue")?;
    git_status_detailed(sandbox)
}

/// Checks out an existing local branch (`create == false`) or creates and switches to a new branch
/// (`create == true`) inside `sandbox`.
pub fn git_checkout_branch(
    sandbox: &WorkspaceSandbox,
    branch: &str,
    create: bool,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let trimmed = validate_branch_name(branch)?;
    let (args, label): (Vec<&str>, String) = if create {
        (
            vec!["checkout", "-b", trimmed.as_str()],
            format!("git checkout -b {trimmed}"),
        )
    } else {
        (
            vec!["checkout", trimmed.as_str()],
            format!("git checkout {trimmed}"),
        )
    };
    let output = run_git_bounded(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, &label)?;
    git_status(sandbox)
}

/// Fetches updates from `remote` (or all configured default remote) with optional `--prune`.
pub fn git_fetch(
    sandbox: &WorkspaceSandbox,
    remote: Option<&str>,
    prune: bool,
) -> Result<GitTransferResult, CodingError> {
    ensure_git_repo(sandbox)?;
    let validated_remote = match remote.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => Some(validate_remote_name(r)?),
        None => None,
    };
    let mut args: Vec<&str> = vec!["fetch"];
    if prune {
        args.push("--prune");
    }
    if let Some(ref r) = validated_remote {
        args.push(r.as_str());
    }
    let label = format!("git {}", args.join(" "));
    let output = run_git_bounded_with_timeout(
        sandbox,
        &args,
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
        Duration::from_millis(DEFAULT_GIT_NETWORK_TIMEOUT_MS),
    )?;
    check_git_success(&output, &label)?;
    let summary = summarize_git_output(&output, "Fetched successfully");
    let status = git_status(sandbox)?;
    Ok(GitTransferResult {
        operation: "fetch".to_owned(),
        remote: validated_remote,
        branch: None,
        summary,
        status,
    })
}

/// Pulls updates from `remote`/`branch` into the current working tree (optionally with `--rebase`).
pub fn git_pull(
    sandbox: &WorkspaceSandbox,
    remote: Option<&str>,
    branch: Option<&str>,
    rebase: bool,
) -> Result<GitTransferResult, CodingError> {
    ensure_git_repo(sandbox)?;
    let validated_remote = match remote.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => Some(validate_remote_name(r)?),
        None => None,
    };
    let validated_branch = match branch.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => Some(validate_branch_name(b)?),
        None => None,
    };
    if validated_branch.is_some() && validated_remote.is_none() {
        return Err(CodingError::InvalidInput(
            "git_pull requires `remote` when `branch` is specified".into(),
        ));
    }
    let mut args: Vec<&str> = vec!["pull"];
    if rebase {
        args.push("--rebase");
    }
    if let Some(ref r) = validated_remote {
        args.push(r.as_str());
    }
    if let Some(ref b) = validated_branch {
        args.push(b.as_str());
    }
    let label = format!("git {}", args.join(" "));
    let output = run_git_bounded_with_timeout(
        sandbox,
        &args,
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
        Duration::from_millis(DEFAULT_GIT_NETWORK_TIMEOUT_MS),
    )?;
    check_git_success(&output, &label)?;
    let summary = summarize_git_output(&output, "Pulled successfully");
    let status = git_status(sandbox)?;
    Ok(GitTransferResult {
        operation: "pull".to_owned(),
        remote: validated_remote,
        branch: validated_branch,
        summary,
        status,
    })
}

/// Pushes to `remote`/`branch`, by default where the settings of git say. With `set_upstream` it
/// publishes the branch, by default the current one, under its own name.
pub fn git_push(
    sandbox: &WorkspaceSandbox,
    remote: Option<&str>,
    branch: Option<&str>,
    set_upstream: bool,
) -> Result<GitTransferResult, CodingError> {
    ensure_git_repo(sandbox)?;
    let validated_remote = match remote.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => Some(validate_remote_name(r)?),
        None => None,
    };
    let validated_branch = match branch.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => Some(validate_branch_name(b)?),
        None => None,
    };
    if validated_branch.is_some() && validated_remote.is_none() {
        return Err(CodingError::InvalidInput(
            "git_push requires `remote` when `branch` is specified".into(),
        ));
    }
    if set_upstream {
        let branch = match validated_branch {
            Some(branch) => branch,
            None => current_branch(sandbox)?,
        };
        let remote = match validated_remote {
            Some(remote) => remote,
            None => remote_to_publish_to(sandbox, &branch)?,
        };
        let commit = git_branch_commit(sandbox, &branch)?.ok_or(CodingError::NothingToPush)?;
        git_publish_branch(sandbox, &remote, &branch, &commit)?;
        return Ok(GitTransferResult {
            operation: "push".to_owned(),
            // It may be an address.
            remote: Some(without_credentials(sandbox, remote.as_bytes())),
            branch: Some(branch),
            summary: "Pushed successfully".to_owned(),
            status: git_status(sandbox)?,
        });
    }
    let mut args: Vec<&str> = vec!["push"];
    if let Some(ref r) = validated_remote {
        args.push(r.as_str());
    }
    if let Some(ref b) = validated_branch {
        args.push(b.as_str());
    }
    let label = format!("git {}", args.join(" "));
    let output = run_git_bounded_with_timeout(
        sandbox,
        &args,
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
        Duration::from_millis(DEFAULT_GIT_NETWORK_TIMEOUT_MS),
    )?;
    check_push(&output, &label)?;
    let summary = summarize_git_output(&output, "Pushed successfully");
    let status = git_status(sandbox)?;
    Ok(GitTransferResult {
        operation: "push".to_owned(),
        remote: validated_remote,
        branch: validated_branch,
        summary,
        status,
    })
}

fn current_branch(sandbox: &WorkspaceSandbox) -> Result<String, CodingError> {
    let head = read_git(sandbox, &["symbolic-ref", "-q", "HEAD"], 4096)?;
    String::from_utf8_lossy(&head.stdout)
        .trim()
        .strip_prefix("refs/heads/")
        .filter(|_| head.status.success())
        .map(str::to_owned)
        .ok_or(CodingError::NotOnBranch)
}

/// The remote that the settings of git send pushes of `branch` to.
fn configured_push_remote(
    sandbox: &WorkspaceSandbox,
    branch: &str,
) -> Result<Option<String>, CodingError> {
    Ok(
        match git_setting(sandbox, &format!("branch.{branch}.pushRemote"))? {
            Some(remote) => Some(remote),
            None => git_setting(sandbox, "remote.pushDefault")?,
        },
    )
}

/// The remote that `branch` follows a branch of. One that follows a local branch has none.
fn followed_remote(
    sandbox: &WorkspaceSandbox,
    branch: &str,
) -> Result<Option<String>, CodingError> {
    let remote = git_setting(sandbox, &format!("branch.{branch}.remote"))?;
    Ok(remote.filter(|remote| remote != "."))
}

fn remote_to_publish_to(sandbox: &WorkspaceSandbox, branch: &str) -> Result<String, CodingError> {
    if let Some(remote) = configured_push_remote(sandbox, branch)? {
        return Ok(remote);
    }
    if let Some(remote) = followed_remote(sandbox, branch)? {
        return Ok(remote);
    }
    let remotes = git_remotes(sandbox)?;
    match default_remote(&remotes) {
        Some(remote) => Ok(remote.to_owned()),
        None if remotes.is_empty() => Err(CodingError::NoRemote),
        None => Err(CodingError::PushRemoteUnset),
    }
}

/// Whether `branch` follows a branch of another remote and is set up to be pushed to `remote`.
fn keeps_its_upstream(
    sandbox: &WorkspaceSandbox,
    branch: &str,
    remote: &str,
) -> Result<bool, CodingError> {
    let to_this_one = configured_push_remote(sandbox, branch)?.is_some_and(|to| to == remote);
    let from_another = followed_remote(sandbox, branch)?.is_some_and(|from| from != remote);
    Ok(to_this_one
        && from_another
        && git_setting(sandbox, &format!("branch.{branch}.merge"))?.is_some())
}

/// The last value of `key`, which is the one that counts.
fn git_setting(sandbox: &WorkspaceSandbox, key: &str) -> Result<Option<String>, CodingError> {
    let output = read_git(sandbox, &["config", "--get", key], 4096)?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    check_git_success(&output, "git config")?;
    let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok((!value.is_empty()).then_some(value))
}

fn check_push(output: &BoundedProcessOutput, command: &str) -> Result<(), CodingError> {
    let refused_as_behind = |line: &str| {
        line.trim_start().starts_with("! [rejected]")
            && (line.ends_with("(fetch first)") || line.ends_with("(non-fast-forward)"))
    };
    if !output.status.success()
        && String::from_utf8_lossy(&output.stderr)
            .lines()
            .any(refused_as_behind)
    {
        return Err(CodingError::RemoteAhead);
    }
    check_git_success(output, command)
}

/// Pushes `commit`, the tip of `branch` that the user confirmed, to the branch of that name on
/// `remote`. No setting for where pushes go has a say in this. The branch then follows it, unless it
/// follows another remote and is set up to be pushed to this one.
pub fn git_publish_branch(
    sandbox: &WorkspaceSandbox,
    remote: &str,
    branch: &str,
    commit: &str,
) -> Result<(), CodingError> {
    let remote = validate_remote_name(remote)?;
    let branch = validate_branch_name(branch)?;
    if git_branch_commit(sandbox, &branch)?.as_deref() != Some(commit) {
        return Err(CodingError::BranchMoved);
    }
    let remote_ref = format!("refs/heads/{branch}");
    let output = run_git_bounded_with_timeout(
        sandbox,
        ["push", &remote, &format!("{commit}:{remote_ref}")],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
        Duration::from_millis(DEFAULT_GIT_NETWORK_TIMEOUT_MS),
    )?;
    check_push(&output, "git push")?;
    if keeps_its_upstream(sandbox, &branch, &remote).unwrap_or(false) {
        return Ok(());
    }
    // The commits are out, so a repository whose settings are locked is no failure.
    for (key, value) in [("remote", &remote), ("merge", &remote_ref)] {
        let key = format!("branch.{branch}.{key}");
        let _ = run_git_bounded(sandbox, &["config", "--replace-all", &key, value], 1024);
    }
    Ok(())
}

/// The commit that is checked out, or `None` without a repository or before its first commit.
pub fn git_head_commit(sandbox: &WorkspaceSandbox) -> Option<String> {
    resolve_commit(sandbox, "HEAD").ok().flatten()
}

/// Whether the current branch has commits that `commit` does not have. `None` if nobody can tell,
/// for example because the repository does not have `commit`.
pub fn git_moved_on_since(sandbox: &WorkspaceSandbox, commit: &str) -> Option<bool> {
    if commit.is_empty() || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let range = format!("{commit}..HEAD");
    let args = ["rev-list", "--max-count=1", &range, "--"];
    let output = read_git(sandbox, &args, 1024).ok()?;
    let is_known = output.status.success();
    is_known.then(|| !output.stdout.trim_ascii().is_empty())
}

/// The commit a local branch points to, or `None` without such a branch.
pub fn git_branch_commit(
    sandbox: &WorkspaceSandbox,
    branch: &str,
) -> Result<Option<String>, CodingError> {
    let branch = validate_branch_name(branch)?;
    resolve_commit(sandbox, &format!("refs/heads/{branch}"))
}

/// Saves local modifications into a new stash entry (`git stash push`).
pub fn git_stash_push(
    sandbox: &WorkspaceSandbox,
    message: Option<&str>,
    include_untracked: bool,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let mut args: Vec<&str> = vec!["stash", "push"];
    if include_untracked {
        args.push("--include-untracked");
    }
    let clean_msg = message
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| {
            if m.contains('\0') {
                return Err(CodingError::InvalidInput(
                    "stash message must not contain null bytes".into(),
                ));
            }
            Ok(m)
        })
        .transpose()?;
    if let Some(msg) = clean_msg {
        args.push("-m");
        args.push(msg);
    }
    let output = run_git_bounded(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, "git stash push")?;
    git_status(sandbox)
}

/// Applies and drops a stash entry (`git stash pop [stash@{index}]`).
pub fn git_stash_pop(
    sandbox: &WorkspaceSandbox,
    index: Option<usize>,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let stash_ref = index.map(|i| format!("stash@{{{i}}}"));
    let mut args: Vec<&str> = vec!["stash", "pop"];
    if let Some(ref r) = stash_ref {
        args.push(r.as_str());
    }
    let output = run_git_bounded(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, "git stash pop")?;
    git_status(sandbox)
}

/// Applies a stash entry without dropping it (`git stash apply [stash@{index}]`).
pub fn git_stash_apply(
    sandbox: &WorkspaceSandbox,
    index: Option<usize>,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let stash_ref = index.map(|i| format!("stash@{{{i}}}"));
    let mut args: Vec<&str> = vec!["stash", "apply"];
    if let Some(ref r) = stash_ref {
        args.push(r.as_str());
    }
    let output = run_git_bounded(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, "git stash apply")?;
    git_status(sandbox)
}

/// Drops a stash entry (`git stash drop [stash@{index}]`) and returns the remaining stashes.
pub fn git_stash_drop(
    sandbox: &WorkspaceSandbox,
    index: Option<usize>,
) -> Result<Vec<GitStashEntry>, CodingError> {
    ensure_git_repo(sandbox)?;
    let stash_ref = index.map(|i| format!("stash@{{{i}}}"));
    let mut args: Vec<&str> = vec!["stash", "drop"];
    if let Some(ref r) = stash_ref {
        args.push(r.as_str());
    }
    let output = run_git_bounded(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&output, "git stash drop")?;
    git_stash_list(sandbox)
}

/// Shows the bounded unified diff for a stash entry (`git stash show -p [stash@{index}]`).
pub fn git_stash_show(
    sandbox: &WorkspaceSandbox,
    index: Option<usize>,
    max_bytes: usize,
) -> Result<GitDiffResult, CodingError> {
    if max_bytes == 0 {
        return Err(CodingError::InvalidInput(
            "max_bytes must be greater than zero".into(),
        ));
    }
    ensure_git_repo(sandbox)?;
    let stash_ref = index.map(|i| format!("stash@{{{i}}}"));
    let mut args: Vec<&str> = vec!["stash", "show", "-p", "--no-color", "--no-ext-diff"];
    if let Some(ref r) = stash_ref {
        args.push(r.as_str());
    }
    git_diff_with_args(sandbox, &args, max_bytes)
}

/// Lists stash entries inside `sandbox` (`git stash list`).
pub fn git_stash_list(sandbox: &WorkspaceSandbox) -> Result<Vec<GitStashEntry>, CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Ok(Vec::new());
    }
    let output = read_git(
        sandbox,
        &["stash", "list", "--format=%gd%x09%H%x09%s"],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&output, "git stash list")?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    for (fallback_idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let (reference, rest) = line.split_once('\t').unwrap_or((line, ""));
        let (commit, raw_msg) = rest.split_once('\t').unwrap_or((rest, ""));
        let index = reference
            .strip_prefix("stash@{")
            .and_then(|s| s.strip_suffix('}'))
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(fallback_idx);
        let (branch, message) = if let Some(rest) = raw_msg
            .strip_prefix("WIP on ")
            .or_else(|| raw_msg.strip_prefix("On "))
        {
            if let Some((b, msg)) = rest.split_once(": ") {
                (Some(b.to_owned()), msg.to_owned())
            } else {
                (None, raw_msg.to_owned())
            }
        } else {
            (None, raw_msg.to_owned())
        };
        entries.push(GitStashEntry {
            index,
            commit: commit.to_owned(),
            reference: reference.to_owned(),
            branch,
            message,
        });
    }
    Ok(entries)
}

/// Returns up to `limit` commit log entries from `branch` (or `HEAD`).
pub fn git_log(
    sandbox: &WorkspaceSandbox,
    limit: usize,
    branch: Option<&str>,
) -> Result<Vec<GitLogEntry>, CodingError> {
    if limit == 0 {
        return Err(CodingError::InvalidInput(
            "git_log limit must be greater than zero".into(),
        ));
    }
    if !is_inside_work_tree(sandbox)? {
        return Ok(Vec::new());
    }
    let capped = limit.min(500);
    let count_arg = format!("-n{capped}");
    let validated_branch = match branch.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => Some(validate_branch_name(b)?),
        None => None,
    };
    let mut args: Vec<&str> = vec![
        "log",
        count_arg.as_str(),
        "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1e",
    ];
    if let Some(ref b) = validated_branch {
        args.push(b.as_str());
    }
    let output = read_git(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("does not have any commits yet")
            || lower.contains("unknown revision")
            || lower.contains("bad default revision 'head'")
        {
            return Ok(Vec::new());
        }
        return Err(CodingError::GitFailed {
            command: format!("git {}", args.join(" ")),
            code: output.status.code(),
            stderr,
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    for record in text.split('\x1e') {
        let record = record.trim_matches(['\r', '\n']);
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(6, '\x1f');
        let hash = fields.next().unwrap_or_default().trim().to_owned();
        let short_hash = fields.next().unwrap_or_default().trim().to_owned();
        let author_name = fields.next().unwrap_or_default().to_owned();
        let author_email = fields.next().unwrap_or_default().to_owned();
        let timestamp = fields.next().unwrap_or_default().trim().to_owned();
        let subject = fields.next().unwrap_or_default().to_owned();
        if !hash.is_empty() {
            entries.push(GitLogEntry {
                hash,
                short_hash,
                author_name,
                author_email,
                timestamp,
                subject,
            });
        }
    }
    Ok(entries)
}

/// Returns bounded commit metadata, `--stat`, and patch diff for revision `rev`.
pub fn git_show_commit(
    sandbox: &WorkspaceSandbox,
    rev: &str,
    max_bytes: usize,
) -> Result<(String, bool), CodingError> {
    let trimmed = rev.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(CodingError::InvalidInput(format!(
            "invalid commit revision `{rev}`"
        )));
    }
    if !is_inside_work_tree(sandbox)? {
        return Ok((String::new(), false));
    }
    let output = read_git(
        sandbox,
        &["show", "--stat", "--patch", trimmed],
        max_bytes.max(1024),
    )?;
    if !output.status.success() && !output.stdout_truncated {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(CodingError::GitFailed {
            command: format!("git show --stat --patch {trimmed}"),
            code: output.status.code(),
            stderr,
        });
    }
    Ok((
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.stdout_truncated,
    ))
}

/// The subset of `paths` that `.gitignore` rules exclude. Empty outside a repository.
pub fn git_ignored_paths<'a>(
    sandbox: &WorkspaceSandbox,
    paths: impl IntoIterator<Item = &'a str>,
) -> Result<BTreeSet<String>, CodingError> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    if input.is_empty() || !is_inside_work_tree(sandbox)? {
        return Ok(BTreeSet::new());
    }
    let output = read_git_with_stdin(sandbox, &["check-ignore", "-z", "--stdin"], &input)?;
    // Exit code 1 means that no path is ignored.
    if output.status.code() != Some(1) {
        check_git_success(&output, "check-ignore")?;
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

pub(crate) fn validate_remote_name(remote: &str) -> Result<String, CodingError> {
    let trimmed = remote.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(CodingError::InvalidInput(format!(
            "invalid git remote name `{remote}`"
        )));
    }
    Ok(trimmed.to_owned())
}

fn summarize_git_output(output: &BoundedProcessOutput, fallback: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    match (stdout.is_empty(), stderr.is_empty()) {
        (false, false) => format!("{stdout}\n{stderr}"),
        (false, true) => stdout,
        (true, false) => stderr,
        (true, true) => fallback.to_owned(),
    }
}

pub(crate) fn validate_branch_name(branch: &str) -> Result<String, CodingError> {
    let trimmed = branch.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(CodingError::InvalidInput(format!(
            "invalid git branch name `{branch}`"
        )));
    }
    Ok(trimmed.to_owned())
}

fn resolve_worktree_path_with_root(
    sandbox: &WorkspaceSandbox,
    worktree_path: &Path,
    approved_root: Option<&Path>,
    allow_existing_worktree: bool,
) -> Result<PathBuf, CodingError> {
    let raw = worktree_path.as_os_str();
    if raw.is_empty() {
        return Err(CodingError::InvalidInput(
            "worktree path must not be empty".into(),
        ));
    }
    if let Some(raw_str) = worktree_path.to_str() {
        let trimmed = raw_str.trim();
        if trimmed.is_empty() || raw_str.contains('\0') {
            return Err(CodingError::InvalidInput(
                "worktree path must be non-empty without null bytes".into(),
            ));
        }
        if trimmed.starts_with('-') {
            return Err(CodingError::InvalidInput(format!(
                "worktree path must not start with `-`: `{raw_str}`"
            )));
        }
    }
    for component in worktree_path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(WorkspaceError::PathEscape {
                path: worktree_path.display().to_string(),
            }
            .into());
        }
    }
    let resolved = if worktree_path.is_relative() {
        sandbox.root().join(worktree_path)
    } else {
        worktree_path.to_path_buf()
    };
    let clean = strip_windows_verbatim_prefix(&resolved);
    if clean
        .to_str()
        .is_some_and(|s| s.trim_start().starts_with('-'))
    {
        return Err(CodingError::InvalidInput(format!(
            "worktree path must not start with `-`: `{}`",
            clean.display()
        )));
    }

    let canon_target = canonicalize_with_missing_tail(&clean).map_err(|_| {
        CodingError::from(WorkspaceError::PathEscape {
            path: worktree_path.display().to_string(),
        })
    })?;
    let canon_clean = strip_windows_verbatim_prefix(&canon_target);

    let mut allowed_roots = vec![strip_windows_verbatim_prefix(sandbox.root())];
    if let Some(extra) = approved_root
        && let Ok(canon_extra) = std::fs::canonicalize(extra)
    {
        allowed_roots.push(strip_windows_verbatim_prefix(&canon_extra));
    }
    if let Some(lilia_home) = std::env::var_os("LILIA_HOME").filter(|v| !v.is_empty()) {
        let wt_dir = PathBuf::from(lilia_home).join("worktrees");
        if let Ok(canon_wt) = canonicalize_with_missing_tail(&wt_dir) {
            allowed_roots.push(strip_windows_verbatim_prefix(&canon_wt));
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
    {
        let wt_dir = PathBuf::from(home).join(".lilia").join("worktrees");
        if let Ok(canon_wt) = canonicalize_with_missing_tail(&wt_dir) {
            allowed_roots.push(strip_windows_verbatim_prefix(&canon_wt));
        }
    }
    let temp_wt = std::env::temp_dir().join("lilia-worktrees");
    if let Ok(canon_temp_wt) = canonicalize_with_missing_tail(&temp_wt) {
        allowed_roots.push(strip_windows_verbatim_prefix(&canon_temp_wt));
    }
    // Support `<lilia_home>/worktrees/<subagent_id>` where `subagent.rs` pre-creates `worktrees`.
    if let Some(parent) = canon_clean.parent()
        && parent.file_name().is_some_and(|n| n == "worktrees")
        && let Ok(meta) = std::fs::symlink_metadata(parent)
        && meta.is_dir()
        && !meta.file_type().is_symlink()
    {
        allowed_roots.push(parent.to_path_buf());
    }
    if allow_existing_worktree && let Ok(existing) = git_worktree_list(sandbox) {
        for wt in existing {
            if let Ok(canon_wt) = std::fs::canonicalize(&wt.path) {
                let clean_wt = strip_windows_verbatim_prefix(&canon_wt);
                if clean_wt != strip_windows_verbatim_prefix(sandbox.root()) {
                    allowed_roots.push(clean_wt);
                }
            }
        }
    }

    if !allowed_roots
        .iter()
        .any(|root| canon_clean == *root || canon_clean.starts_with(root))
    {
        return Err(WorkspaceError::PathEscape {
            path: worktree_path.display().to_string(),
        }
        .into());
    }

    Ok(canon_clean)
}

fn canonicalize_with_missing_tail(path: &Path) -> Result<PathBuf, std::io::Error> {
    let mut probe = path.to_path_buf();
    let mut missing: Vec<OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&probe) {
            Ok(_) => {
                let mut canon = std::fs::canonicalize(&probe)?;
                for part in missing.iter().rev() {
                    canon.push(part);
                }
                return Ok(canon);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = probe.file_name().map(OsStr::to_os_string) else {
                    return Err(err);
                };
                missing.push(name);
                if !probe.pop() {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(raw) = path.to_str() {
            if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{unc}"));
            }
            if let Some(stripped) = raw.strip_prefix(r"\\?\") {
                return PathBuf::from(stripped);
            }
        }
    }
    path.to_path_buf()
}

fn git_diff_with_args(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    max_bytes: usize,
) -> Result<GitDiffResult, CodingError> {
    if max_bytes == 0 {
        return Err(CodingError::InvalidInput(
            "max_bytes must be greater than zero".into(),
        ));
    }
    if !is_inside_work_tree(sandbox)? {
        return Ok(GitDiffResult {
            is_git_repo: false,
            files: Vec::new(),
            raw_diff: String::new(),
            truncated: false,
        });
    }
    let mut out = read_git(sandbox, args, max_bytes)?;
    if !out.status.success() && !out.stdout_truncated {
        return Err(CodingError::GitFailed {
            command: format!("git {}", args.join(" ")),
            code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        });
    }
    if out.stdout_truncated {
        trim_incomplete_utf8_tail(&mut out.stdout);
    }
    let raw_diff = String::from_utf8_lossy(&out.stdout).into_owned();
    let files = parse_unified_diff(&raw_diff);
    Ok(GitDiffResult {
        is_git_repo: true,
        files,
        raw_diff,
        truncated: out.stdout_truncated,
    })
}

fn extract_file_hunk_patch(
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
    staged: bool,
    hunk: &ShownHunk,
) -> Result<String, CodingError> {
    // The patch goes into `git apply`, so it has what the repository's filters make of the file, as
    // `git add` does. A hunk that was shown without them does not match then.
    let mut args = vec!["diff", "--no-color"];
    args.extend(PLAIN_PATCH);
    if staged {
        args.push("--cached");
    }
    args.extend(["--", rel_path]);
    let diff_out = run_git_bounded(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&diff_out, &format!("git {}", args.join(" ")))?;
    if diff_out.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
        });
    }
    let raw = String::from_utf8_lossy(&diff_out.stdout);
    parse_unified_diff(&raw)
        .first()
        .and_then(|file| {
            file.hunks
                .iter()
                .position(|candidate| hunk.matches(candidate, staged))
        })
        .and_then(|index| extract_single_hunk_patch_from_raw(&raw, index))
        .ok_or(CodingError::HunkChanged)
}

pub(crate) fn ensure_git_repo(sandbox: &WorkspaceSandbox) -> Result<(), CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Err(CodingError::GitFailed {
            command: "git rev-parse --is-inside-work-tree".to_owned(),
            code: Some(128),
            stderr: "workspace is not a git repository".to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn check_git_success(
    output: &BoundedProcessOutput,
    command: &str,
) -> Result<(), CodingError> {
    if !output.status.success() {
        return Err(CodingError::GitFailed {
            command: command.to_owned(),
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(())
}

/// Like [`normalize_sandbox_git_path`], but names a symbolic link itself and not its target.
fn normalize_git_entry_path(sandbox: &WorkspaceSandbox, raw: &str) -> Result<String, CodingError> {
    let path = Path::new(raw);
    let is_link = path.is_relative()
        && sandbox
            .root()
            .join(path)
            .symlink_metadata()
            .is_ok_and(|entry| entry.is_symlink());
    let Some(name) = path.file_name().and_then(OsStr::to_str).filter(|_| is_link) else {
        return normalize_sandbox_git_path(sandbox, raw);
    };
    match path.parent().and_then(Path::to_str) {
        None | Some("" | ".") => Ok(name.to_owned()),
        Some(parent) => Ok(format!(
            "{}/{name}",
            normalize_sandbox_git_path(sandbox, parent)?
        )),
    }
}

fn normalize_sandbox_git_path(
    sandbox: &WorkspaceSandbox,
    raw: &str,
) -> Result<String, CodingError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(WorkspaceError::InvalidPath {
            path: raw.to_owned(),
            reason: "git path must be non-empty without null bytes".into(),
        }
        .into());
    }
    // Existing paths go through full canonical sandbox validation.
    if let Ok(resolved) = sandbox.resolve_existing(trimmed) {
        return Ok(sandbox.relative_path(&resolved)?);
    }
    // Support deleted files in working tree while still strictly rejecting path escapes.
    let path = Path::new(trimmed);
    for component in path.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(WorkspaceError::PathEscape {
                path: raw.to_owned(),
            }
            .into());
        }
    }
    let normalized = trimmed.replace('\\', "/");
    let rel = normalized.trim_start_matches("./");
    if rel.is_empty() || rel == "." {
        return Err(WorkspaceError::InvalidPath {
            path: raw.to_owned(),
            reason: "git file path must reference a file inside the workspace".into(),
        }
        .into());
    }
    Ok(rel.to_owned())
}

/// Whether a git call may run commands that the repository's settings name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Only looks, so it must not.
    Read,
    /// The user or the agent wants a change, and git makes it the way the repository is set up.
    Write,
}

fn git_command(
    sandbox: &WorkspaceSandbox,
    access: Access,
    args: &[OsString],
) -> Result<Command, CodingError> {
    let mut command = match access {
        Access::Read => {
            read_only_git(sandbox.root(), args).map_err(|error| match error.kind() {
                ErrorKind::Other | ErrorKind::TimedOut => CodingError::GitFailed {
                    command: "git config --list".to_owned(),
                    code: None,
                    stderr: error.to_string(),
                },
                _ => CodingError::GitSpawn(error),
            })?
        }
        Access::Write => {
            let mut command = Command::new("git");
            command
                .current_dir(sandbox.root())
                .args(READABLE_OUTPUT)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_OPTIONAL_LOCKS", "0");
            ProcessTreeGuard::configure_command(&mut command, true);
            command
        }
    };
    command
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}

/// Runs a git command that only reads.
pub(crate) fn read_git(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    max_stdout_bytes: usize,
) -> Result<BoundedProcessOutput, CodingError> {
    git_with_access(sandbox, Access::Read, args, max_stdout_bytes)
}

pub(crate) fn git_with_access<I, S>(
    sandbox: &WorkspaceSandbox,
    access: Access,
    args: I,
    max_stdout_bytes: usize,
) -> Result<BoundedProcessOutput, CodingError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let timeout = Duration::from_millis(DEFAULT_GIT_TIMEOUT_MS);
    run_git_concealed(sandbox, access, args, &[], max_stdout_bytes, timeout)
}

pub(crate) fn read_git_with_stdin(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    stdin_bytes: &[u8],
) -> Result<BoundedProcessOutput, CodingError> {
    let timeout = Duration::from_millis(DEFAULT_GIT_TIMEOUT_MS);
    git_with_stdin(sandbox, Access::Read, args, stdin_bytes, timeout)
}

pub(crate) fn run_git_with_stdin(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    stdin_bytes: &[u8],
) -> Result<BoundedProcessOutput, CodingError> {
    run_git_with_stdin_timeout(
        sandbox,
        args,
        stdin_bytes,
        Duration::from_millis(DEFAULT_GIT_TIMEOUT_MS),
    )
}

pub(crate) fn run_git_with_stdin_timeout(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    stdin_bytes: &[u8],
    timeout: Duration,
) -> Result<BoundedProcessOutput, CodingError> {
    git_with_stdin(sandbox, Access::Write, args, stdin_bytes, timeout)
}

fn git_with_stdin(
    sandbox: &WorkspaceSandbox,
    access: Access,
    args: &[&str],
    stdin_bytes: &[u8],
    timeout: Duration,
) -> Result<BoundedProcessOutput, CodingError> {
    const MAX_STDERR_BYTES: usize = 64 * 1024;
    let collected_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let mut command = git_command(sandbox, access, &collected_args)?;
    command.stdin(Stdio::piped());

    let mut child = command.spawn().map_err(CodingError::GitSpawn)?;
    let mut tree_guard = ProcessTreeGuard::attach(&child);
    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CodingError::InvalidInput("failed to capture git stdout".into()))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CodingError::InvalidInput("failed to capture git stderr".into()))?;

    let owned_stdin = stdin_bytes.to_vec();
    let (in_tx, in_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let res = (|| -> std::io::Result<()> {
            if let Some(mut stdin) = stdin_pipe {
                stdin.write_all(&owned_stdin)?;
                stdin.flush()?;
            }
            Ok(())
        })();
        let _ = in_tx.send(res);
    });
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = out_tx.send(read_bounded(stdout_pipe, DEFAULT_MAX_GIT_OUTPUT_BYTES));
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = err_tx.send(read_bounded(&mut stderr_pipe, MAX_STDERR_BYTES));
        // Hooks print here. One that is cut off fails for that alone.
        let _ = std::io::copy(&mut stderr_pipe, &mut std::io::sink());
    });

    let status = wait_child_with_timeout(&mut child, &mut tree_guard, timeout, args)?;
    let _ = in_rx.recv_timeout(Duration::from_millis(500));
    let (stdout, stdout_truncated) = out_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| Ok((Vec::new(), false)))?;
    let (stderr, _) = err_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| Ok((Vec::new(), false)))?;
    tree_guard.terminate();

    Ok(BoundedProcessOutput {
        status,
        stdout,
        stdout_truncated,
        stderr: without_credentials(sandbox, &stderr).into_bytes(),
    })
}

pub(crate) fn is_inside_work_tree(sandbox: &WorkspaceSandbox) -> Result<bool, CodingError> {
    let output = read_git(sandbox, &["rev-parse", "--is-inside-work-tree"], 1024)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if is_not_git_repo_error(&stderr) {
            return Ok(false);
        }
        return Err(CodingError::GitFailed {
            command: "git rev-parse --is-inside-work-tree".to_owned(),
            code: output.status.code(),
            stderr,
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim() == "true")
}

pub(crate) fn run_git_bounded(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    max_stdout_bytes: usize,
) -> Result<BoundedProcessOutput, CodingError> {
    run_git_bounded_with_timeout(
        sandbox,
        args,
        max_stdout_bytes,
        Duration::from_millis(DEFAULT_GIT_TIMEOUT_MS),
    )
}

pub(crate) fn run_git_bounded_with_env(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    envs: &[(&str, &str)],
    max_stdout_bytes: usize,
) -> Result<BoundedProcessOutput, CodingError> {
    run_git_concealed(
        sandbox,
        Access::Write,
        args,
        envs,
        max_stdout_bytes,
        Duration::from_millis(DEFAULT_GIT_TIMEOUT_MS),
    )
}

pub(crate) fn run_git_bounded_with_timeout<I, S>(
    sandbox: &WorkspaceSandbox,
    args: I,
    max_stdout_bytes: usize,
    timeout: Duration,
) -> Result<BoundedProcessOutput, CodingError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_concealed(sandbox, Access::Write, args, &[], max_stdout_bytes, timeout)
}

fn run_git_concealed<I, S>(
    sandbox: &WorkspaceSandbox,
    access: Access,
    args: I,
    envs: &[(&str, &str)],
    max_stdout_bytes: usize,
    timeout: Duration,
) -> Result<BoundedProcessOutput, CodingError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut output = run_git_unfiltered(sandbox, access, args, envs, max_stdout_bytes, timeout)?;
    output.stderr = without_credentials(sandbox, &output.stderr).into_bytes();
    Ok(output)
}

/// Leaves the credentials of remotes in what git printed.
fn run_git_unfiltered<I, S>(
    sandbox: &WorkspaceSandbox,
    access: Access,
    args: I,
    envs: &[(&str, &str)],
    max_stdout_bytes: usize,
    timeout: Duration,
) -> Result<BoundedProcessOutput, CodingError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    const MAX_STDERR_BYTES: usize = 64 * 1024;
    let collected_args: Vec<OsString> = args
        .into_iter()
        .map(|s| s.as_ref().to_os_string())
        .collect();

    let mut command = git_command(sandbox, access, &collected_args)?;
    for (k, v) in envs {
        command.env(k, v);
    }
    command.stdin(Stdio::null());

    let mut child = command.spawn().map_err(CodingError::GitSpawn)?;
    let mut tree_guard = ProcessTreeGuard::attach(&child);
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CodingError::InvalidInput("failed to capture git stdout".into()))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CodingError::InvalidInput("failed to capture git stderr".into()))?;

    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = out_tx.send(read_bounded(stdout_pipe, max_stdout_bytes));
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = err_tx.send(read_bounded(&mut stderr_pipe, MAX_STDERR_BYTES));
        // Hooks print here. One that is cut off fails for that alone.
        let _ = std::io::copy(&mut stderr_pipe, &mut std::io::sink());
    });

    let deadline = Instant::now() + timeout;
    let mut stdout_result: Option<(Vec<u8>, bool)> = None;
    let status = loop {
        if stdout_result.is_none()
            && let Ok(res) = out_rx.try_recv()
        {
            let (buf, truncated) = res?;
            let was_truncated = truncated;
            stdout_result = Some((buf, truncated));
            if was_truncated {
                tree_guard.terminate();
                let _ = child.kill();
                break child.wait()?;
            }
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            tree_guard.terminate();
            let _ = child.kill();
            let _ = child.wait();
            return Err(CodingError::GitFailed {
                command: format_git_cmd_os(&collected_args),
                code: None,
                stderr: format!("git command timed out after {}ms", timeout.as_millis()),
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let (stdout, stdout_truncated) = match stdout_result {
        Some(res) => res,
        None => out_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|_| Ok((Vec::new(), false)))?,
    };
    let (stderr, _) = err_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| Ok((Vec::new(), false)))?;
    tree_guard.terminate();

    Ok(BoundedProcessOutput {
        status,
        stdout,
        stdout_truncated,
        stderr,
    })
}

/// What a program said about this repository, without the credentials of its remotes.
pub(crate) fn without_credentials(sandbox: &WorkspaceSandbox, said: &[u8]) -> String {
    let said = String::from_utf8_lossy(said);
    if said.trim().is_empty() {
        return String::new();
    }
    let configured = run_git_unfiltered(
        sandbox,
        Access::Read,
        ["config", "--list", "-z"],
        &[],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
        Duration::from_millis(DEFAULT_GIT_TIMEOUT_MS),
    )
    .map(|output| output.stdout)
    .unwrap_or_default();
    conceal(&said, &String::from_utf8_lossy(&configured))
}

/// Runs a hook the way git does: with the settings and language of the user, not those that make
/// git's own output readable here. What it prints goes to `log`; one that prints more than `limit`
/// bytes is stopped.
pub(crate) fn run_git_hook(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    envs: &[(&str, &str)],
    log: &Path,
    limit: usize,
    timeout: Duration,
) -> Result<ExitStatus, CodingError> {
    let output = std::fs::File::create(log)?;
    let mut command = Command::new("git");
    command
        .current_dir(sandbox.root())
        .args(["hook", "run", "--ignore-missing"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output);
    ProcessTreeGuard::configure_command(&mut command, true);
    let mut child = command.spawn().map_err(CodingError::GitSpawn)?;
    let mut tree_guard = ProcessTreeGuard::attach(&child);
    let status = wait_child_until(&mut child, &mut tree_guard, timeout, args, || {
        let printed = std::fs::metadata(log).map_or(0, |meta| meta.len());
        (printed > limit as u64).then_some(CodingError::OutputTooLarge { limit })
    });
    tree_guard.terminate();
    status
}

/// Creates or removes worktrees, whose paths need not be valid UTF-8.
fn run_git_on_worktree<I, S>(
    sandbox: &WorkspaceSandbox,
    args: I,
    max_stdout_bytes: usize,
) -> Result<BoundedProcessOutput, CodingError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_bounded_with_timeout(sandbox, args, max_stdout_bytes, WORKTREE_TIMEOUT)
}

fn wait_child_with_timeout(
    child: &mut std::process::Child,
    tree_guard: &mut ProcessTreeGuard,
    timeout: Duration,
    args: &[&str],
) -> Result<ExitStatus, CodingError> {
    wait_child_until(child, tree_guard, timeout, args, || None)
}

/// Stops the child on a timeout and as soon as `stop` gives a reason.
fn wait_child_until(
    child: &mut std::process::Child,
    tree_guard: &mut ProcessTreeGuard,
    timeout: Duration,
    args: &[&str],
    stop: impl Fn() -> Option<CodingError>,
) -> Result<ExitStatus, CodingError> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let reason = stop().or_else(|| {
            (Instant::now() >= deadline).then(|| CodingError::GitFailed {
                command: format!("git {}", args.join(" ")),
                code: None,
                stderr: format!("git command timed out after {}ms", timeout.as_millis()),
            })
        });
        if let Some(reason) = reason {
            tree_guard.terminate();
            let _ = child.kill();
            let _ = child.wait();
            return Err(reason);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn format_git_cmd_os(args: &[OsString]) -> String {
    let parts: Vec<String> = args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    format!("git {}", parts.join(" "))
}

pub(crate) fn read_bounded(
    mut reader: impl Read,
    limit: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buf = Vec::with_capacity(limit.min(8192));
    reader
        .by_ref()
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut buf)?;
    let truncated = buf.len() > limit;
    if truncated {
        buf.truncate(limit);
    }
    Ok((buf, truncated))
}

fn is_not_git_repo_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("not a git repository") || lower.contains("must be run in a work tree")
}

fn is_unmerged_xy(x: u8, y: u8) -> bool {
    matches!(
        (x, y),
        (b'U', b'U')
            | (b'A', b'A')
            | (b'D', b'D')
            | (b'A', b'U')
            | (b'U', b'A')
            | (b'D', b'U')
            | (b'U', b'D')
    )
}

/// Parses `git status --porcelain=v1 -b -z` into a [`GitDetailedStatusSnapshot`], placing
/// unmerged conflict entries (`UU`/`AA`/`DD`/`AU`/`UA`/`DU`/`UD`) in `unmerged` instead of
/// duplicating them into `staged` and `unstaged`, and parsing `[ahead N, behind M]`.
pub fn parse_git_status_porcelain_z_detailed(raw: &[u8]) -> GitDetailedStatusSnapshot {
    let mut snapshot = GitDetailedStatusSnapshot {
        is_git_repo: true,
        ..Default::default()
    };

    let mut records = raw.split(|byte| *byte == 0).peekable();
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if let Some(branch_bytes) = record.strip_prefix(b"## ") {
            let line = String::from_utf8_lossy(branch_bytes);
            let (branch, upstream, ahead, behind, _) = parse_branch_header_detailed(&line);
            snapshot.has_commits = !UNBORN_HEADERS.iter().any(|text| line.starts_with(text));
            snapshot.branch = branch;
            snapshot.upstream = upstream;
            snapshot.ahead = ahead;
            snapshot.behind = behind;
            continue;
        }
        if record.len() < 4 || record[2] != b' ' {
            continue;
        }
        let x = record[0];
        let y = record[1];
        let path = String::from_utf8_lossy(&record[3..]).into_owned();
        if x == b'?' && y == b'?' {
            snapshot.untracked.push(path);
            continue;
        }
        if is_unmerged_xy(x, y) {
            snapshot.unmerged.push(GitStatusEntry {
                path,
                status: format!("{}{}", x as char, y as char),
            });
            continue;
        }
        if x != b' ' && x != b'?' {
            snapshot.staged.push(path.clone());
        }
        if y != b' ' && y != b'?' {
            snapshot.unstaged.push(path);
        }
        // In `-z` format, renames (`R`) and copies (`C`) append the original path as the next NUL token.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = records.next();
        }
    }

    snapshot.staged.sort();
    snapshot.unstaged.sort();
    snapshot.untracked.sort();
    snapshot
        .unmerged
        .sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.status.cmp(&b.status)));
    snapshot
}

/// Parses `git status --porcelain=v2 --branch -z` output into [`GitDetailedStatusSnapshot`].
pub fn parse_git_status_porcelain_v2_z(raw: &[u8]) -> GitDetailedStatusSnapshot {
    let mut snapshot = GitDetailedStatusSnapshot {
        is_git_repo: true,
        ..Default::default()
    };

    let mut records = raw.split(|byte| *byte == 0).peekable();
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if let Some(rest) = record.strip_prefix(b"# ") {
            let line = String::from_utf8_lossy(rest);
            if let Some(head) = line.strip_prefix("branch.head ") {
                let h = head.trim();
                snapshot.branch = if h.is_empty() || h == "(detached)" {
                    None
                } else {
                    Some(h.to_owned())
                };
            } else if let Some(commit) = line.strip_prefix("branch.oid ") {
                snapshot.has_commits = commit.trim() != "(initial)";
            } else if let Some(up) = line.strip_prefix("branch.upstream ") {
                let u = up.trim();
                if !u.is_empty() {
                    snapshot.upstream = Some(u.to_owned());
                }
            } else if let Some(ab) = line.strip_prefix("branch.ab ") {
                for tok in ab.split_whitespace() {
                    if let Some(n) = tok.strip_prefix('+').and_then(|s| s.parse::<usize>().ok()) {
                        snapshot.ahead = n;
                    } else if let Some(n) =
                        tok.strip_prefix('-').and_then(|s| s.parse::<usize>().ok())
                    {
                        snapshot.behind = n;
                    }
                }
            }
            continue;
        }
        if let Some(path_bytes) = record.strip_prefix(b"? ") {
            snapshot
                .untracked
                .push(String::from_utf8_lossy(path_bytes).into_owned());
            continue;
        }
        if record.starts_with(b"1 ") {
            let line = String::from_utf8_lossy(record);
            let mut parts = line.splitn(9, ' ');
            let _tag = parts.next();
            let xy = parts.next().unwrap_or("");
            for _ in 0..6 {
                let _ = parts.next();
            }
            if let Some(path) = parts.next() {
                let bytes = xy.as_bytes();
                if bytes.len() == 2 {
                    if bytes[0] != b'.' {
                        snapshot.staged.push(path.to_owned());
                    }
                    if bytes[1] != b'.' {
                        snapshot.unstaged.push(path.to_owned());
                    }
                }
            }
            continue;
        }
        if record.starts_with(b"2 ") {
            let line = String::from_utf8_lossy(record);
            let mut parts = line.splitn(10, ' ');
            let _tag = parts.next();
            let xy = parts.next().unwrap_or("");
            for _ in 0..7 {
                let _ = parts.next();
            }
            if let Some(path) = parts.next() {
                let bytes = xy.as_bytes();
                if bytes.len() == 2 {
                    if bytes[0] != b'.' {
                        snapshot.staged.push(path.to_owned());
                    }
                    if bytes[1] != b'.' {
                        snapshot.unstaged.push(path.to_owned());
                    }
                }
            }
            // Porcelain v2 `-z` appends `<origPath>` as the next NUL record for type `2`.
            let _ = records.next();
            continue;
        }
        if record.starts_with(b"u ") {
            let line = String::from_utf8_lossy(record);
            let mut parts = line.splitn(11, ' ');
            let _tag = parts.next();
            let xy = parts.next().unwrap_or("");
            for _ in 0..8 {
                let _ = parts.next();
            }
            if let Some(path) = parts.next() {
                snapshot.unmerged.push(GitStatusEntry {
                    path: path.to_owned(),
                    status: xy.to_owned(),
                });
            }
        }
    }

    snapshot.staged.sort();
    snapshot.unstaged.sort();
    snapshot.untracked.sort();
    snapshot
        .unmerged
        .sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.status.cmp(&b.status)));
    snapshot
}

fn parse_git_status_porcelain_z(raw: &[u8]) -> GitStatusSnapshot {
    let detailed = parse_git_status_porcelain_z_detailed(raw);
    GitStatusSnapshot {
        branch: detailed.branch,
        staged: detailed.staged,
        unstaged: detailed.unstaged,
        untracked: detailed.untracked,
        is_git_repo: detailed.is_git_repo,
        has_commits: detailed.has_commits,
    }
}

/// How git introduces the branch of a repository without commits.
const UNBORN_HEADERS: [&str; 2] = ["No commits yet on ", "Initial commit on "];

fn parse_branch_header_detailed(
    header: &str,
) -> (Option<String>, Option<String>, usize, usize, bool) {
    let trimmed = header.trim();
    if trimmed.starts_with("HEAD (no branch)") || trimmed.is_empty() {
        return (None, None, 0, 0, false);
    }
    if let Some(branch) = UNBORN_HEADERS
        .iter()
        .find_map(|text| trimmed.strip_prefix(text))
    {
        return (Some(branch.trim().to_owned()), None, 0, 0, false);
    }
    let (ahead, behind, gone) = if let Some(bracket_start) = trimmed.rfind(" [") {
        parse_track_counts(&trimmed[bracket_start + 1..])
    } else {
        (0, 0, false)
    };
    let head_part = trimmed
        .rfind(" [")
        .map(|idx| &trimmed[..idx])
        .unwrap_or(trimmed);
    let (branch, upstream) = if let Some((b, u)) = head_part.split_once("...") {
        (
            Some(b.trim().to_owned()).filter(|s| !s.is_empty()),
            Some(u.trim().to_owned()).filter(|s| !s.is_empty()),
        )
    } else {
        (
            Some(head_part.trim().to_owned()).filter(|s| !s.is_empty()),
            None,
        )
    };
    (branch, upstream, ahead, behind, gone)
}

fn parse_track_counts(track: &str) -> (usize, usize, bool) {
    let inner = track
        .trim()
        .strip_prefix('[')
        .unwrap_or(track.trim())
        .strip_suffix(']')
        .unwrap_or(track.trim());
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let mut gone = false;
    for part in inner.split(',') {
        let p = part.trim();
        if let Some(num) = p.strip_prefix("ahead ") {
            if let Ok(n) = num.trim().parse::<usize>() {
                ahead = n;
            }
        } else if let Some(num) = p.strip_prefix("behind ") {
            if let Ok(n) = num.trim().parse::<usize>() {
                behind = n;
            }
        } else if p == "gone" {
            gone = true;
        }
    }
    (ahead, behind, gone)
}

fn parse_worktree_porcelain(raw: &str) -> Vec<WorktreeInfo> {
    let mut worktrees = Vec::new();
    let mut current: Option<WorktreeInfo> = None;

    for raw_line in raw.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            if let Some(finished) = current.take() {
                worktrees.push(finished);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(finished) = current.take() {
                worktrees.push(finished);
            }
            current = Some(WorktreeInfo {
                path: path.to_owned(),
                ..Default::default()
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(head) = line.strip_prefix("HEAD ") {
            entry.head = Some(head.to_owned());
        } else if let Some(branch) = line.strip_prefix("branch ") {
            entry.branch = Some(
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_owned(),
            );
        } else if line == "bare" {
            entry.is_bare = true;
        } else if line == "detached" {
            entry.is_detached = true;
        } else if line == "locked" || line.starts_with("locked ") {
            entry.is_locked = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            entry.is_prunable = true;
        }
    }

    if let Some(finished) = current.take() {
        worktrees.push(finished);
    }
    worktrees
}

fn trim_incomplete_utf8_tail(bytes: &mut Vec<u8>) {
    let trim_limit = bytes.len().saturating_sub(3);
    while bytes.len() > trim_limit {
        if std::str::from_utf8(bytes).is_ok() {
            break;
        }
        bytes.pop();
    }
}
