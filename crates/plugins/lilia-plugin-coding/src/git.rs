use std::io::{Read, Write};
use std::path::{Component, Path};
use std::process::{Command, ExitStatus, Stdio};

use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};
use serde::{Deserialize, Serialize};

use crate::CodingError;
use crate::diff::{DiffFile, extract_single_hunk_patch_from_raw, parse_unified_diff};

/// Default byte cap for unified diff output (256 KiB).
pub const DEFAULT_MAX_DIFF_BYTES: usize = 256 * 1024;
/// Default byte cap for structured git metadata commands (1 MiB).
pub const DEFAULT_MAX_GIT_OUTPUT_BYTES: usize = 1024 * 1024;

/// Snapshot of git working tree and index status inside a workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusSnapshot {
    pub branch: Option<String>,
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
    pub untracked: Vec<String>,
    pub is_git_repo: bool,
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

/// Result of creating a git commit inside a workspace repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitResult {
    pub commit_hash: String,
    pub summary: String,
}

struct BoundedProcessOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
}

/// Inspects git status inside `sandbox.root()` using direct `Command::new("git")`.
pub fn git_status(sandbox: &WorkspaceSandbox) -> Result<GitStatusSnapshot, CodingError> {
    let output = run_git_bounded(
        sandbox,
        &["status", "--porcelain=v1", "-b", "-z"],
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

/// Collects a bounded unified diff (staged + unstaged against `HEAD`, or cached + working tree
/// on an unborn branch) inside `sandbox.root()`.
pub fn git_diff(sandbox: &WorkspaceSandbox) -> Result<GitDiffResult, CodingError> {
    git_diff_bounded(sandbox, DEFAULT_MAX_DIFF_BYTES)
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

    let head_check = run_git_bounded(sandbox, &["rev-parse", "--verify", "--quiet", "HEAD"], 4096)?;

    let (mut raw_bytes, truncated) = if head_check.status.success() {
        let diff_out = run_git_bounded(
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
        let cached = run_git_bounded(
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
                    run_git_bounded(sandbox, &["diff", "--no-color", "--no-ext-diff"], remaining)?;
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

    let output = run_git_bounded(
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
    let has_head = run_git_bounded(sandbox, &["rev-parse", "--verify", "--quiet", "HEAD"], 4096)?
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
    let tracked = run_git_bounded(sandbox, &["ls-files", "--error-unmatch", "--", &rel], 4096)?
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
    hunk_index: usize,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let patch = extract_file_hunk_patch(sandbox, &rel, false, hunk_index)?;
    let output = run_git_with_stdin(
        sandbox,
        &["apply", "--cached", "--whitespace=nowarn", "-"],
        patch.as_bytes(),
    )?;
    check_git_success(
        &output,
        &format!("git apply --cached (hunk {hunk_index} of {rel})"),
    )?;
    git_status(sandbox)
}

/// Unstages a single staged hunk (`hunk_index`, 0-based) for `path` using `git apply --cached -R`.
pub fn git_unstage_hunk(
    sandbox: &WorkspaceSandbox,
    path: &str,
    hunk_index: usize,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let patch = extract_file_hunk_patch(sandbox, &rel, true, hunk_index)?;
    let output = run_git_with_stdin(
        sandbox,
        &["apply", "--cached", "-R", "--whitespace=nowarn", "-"],
        patch.as_bytes(),
    )?;
    check_git_success(
        &output,
        &format!("git apply --cached -R (hunk {hunk_index} of {rel})"),
    )?;
    git_status(sandbox)
}

/// Reverts a single unstaged working-tree hunk (`hunk_index`, 0-based) for `path` using `git apply -R`.
pub fn git_revert_hunk(
    sandbox: &WorkspaceSandbox,
    path: &str,
    hunk_index: usize,
) -> Result<GitStatusSnapshot, CodingError> {
    ensure_git_repo(sandbox)?;
    let rel = normalize_sandbox_git_path(sandbox, path)?;
    let patch = extract_file_hunk_patch(sandbox, &rel, false, hunk_index)?;
    let output = run_git_with_stdin(
        sandbox,
        &["apply", "-R", "--whitespace=nowarn", "-"],
        patch.as_bytes(),
    )?;
    check_git_success(
        &output,
        &format!("git apply -R (hunk {hunk_index} of {rel})"),
    )?;
    git_status(sandbox)
}

/// Creates a git commit with `message` for currently staged changes in `sandbox`.
pub fn git_commit(
    sandbox: &WorkspaceSandbox,
    message: &str,
) -> Result<GitCommitResult, CodingError> {
    ensure_git_repo(sandbox)?;
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err(CodingError::InvalidInput(
            "commit message must not be empty".into(),
        ));
    }
    let output = run_git_bounded(
        sandbox,
        &["commit", "-m", trimmed],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&output, "git commit")?;
    let head = run_git_bounded(sandbox, &["rev-parse", "HEAD"], 1024)?;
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
    let mut out = run_git_bounded(sandbox, args, max_bytes)?;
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
    hunk_index: usize,
) -> Result<String, CodingError> {
    let args: Vec<&str> = if staged {
        vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--cached",
            "--",
            rel_path,
        ]
    } else {
        vec!["diff", "--no-color", "--no-ext-diff", "--", rel_path]
    };
    let diff_out = run_git_bounded(sandbox, &args, DEFAULT_MAX_GIT_OUTPUT_BYTES)?;
    check_git_success(&diff_out, &format!("git {}", args.join(" ")))?;
    if diff_out.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: DEFAULT_MAX_GIT_OUTPUT_BYTES,
        });
    }
    let raw = String::from_utf8_lossy(&diff_out.stdout);
    extract_single_hunk_patch_from_raw(&raw, hunk_index).ok_or_else(|| CodingError::InvalidPatch {
        path: rel_path.to_owned(),
        reason: format!(
            "hunk index {hunk_index} not found in {} diff for `{rel_path}`",
            if staged { "staged" } else { "unstaged" }
        ),
    })
}

fn ensure_git_repo(sandbox: &WorkspaceSandbox) -> Result<(), CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Err(CodingError::GitFailed {
            command: "git rev-parse --is-inside-work-tree".to_owned(),
            code: Some(128),
            stderr: "workspace is not a git repository".to_owned(),
        });
    }
    Ok(())
}

fn check_git_success(output: &BoundedProcessOutput, command: &str) -> Result<(), CodingError> {
    if !output.status.success() {
        return Err(CodingError::GitFailed {
            command: command.to_owned(),
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(())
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

fn git_command(sandbox: &WorkspaceSandbox, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(sandbox.root())
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn run_git_with_stdin(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    stdin_bytes: &[u8],
) -> Result<BoundedProcessOutput, CodingError> {
    const MAX_STDERR_BYTES: usize = 64 * 1024;
    let mut command = git_command(sandbox, args);
    command.stdin(Stdio::piped());

    let mut child = command.spawn().map_err(CodingError::GitSpawn)?;
    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CodingError::InvalidInput("failed to capture git stdout".into()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CodingError::InvalidInput("failed to capture git stderr".into()))?;

    let (stdin_res, stdout_res, stderr_res) = std::thread::scope(|scope| {
        let out_handle = scope.spawn(|| read_bounded(stdout_pipe, DEFAULT_MAX_GIT_OUTPUT_BYTES));
        let err_handle = scope.spawn(|| read_bounded(stderr_pipe, MAX_STDERR_BYTES));
        let in_handle = scope.spawn(move || -> std::io::Result<()> {
            if let Some(mut stdin) = stdin_pipe {
                stdin.write_all(stdin_bytes)?;
                stdin.flush()?;
            }
            Ok(())
        });
        let in_res = in_handle
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("stdin writer thread panicked")));
        let out = out_handle
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("stdout reader thread panicked")));
        let err = err_handle
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("stderr reader thread panicked")));
        (in_res, out, err)
    });

    stdin_res?;
    let (stdout, stdout_truncated) = stdout_res?;
    let (stderr, _) = stderr_res?;
    let status = child.wait()?;
    Ok(BoundedProcessOutput {
        status,
        stdout,
        stdout_truncated,
        stderr,
    })
}

fn is_inside_work_tree(sandbox: &WorkspaceSandbox) -> Result<bool, CodingError> {
    let output = run_git_bounded(sandbox, &["rev-parse", "--is-inside-work-tree"], 1024)?;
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

fn run_git_bounded(
    sandbox: &WorkspaceSandbox,
    args: &[&str],
    max_stdout_bytes: usize,
) -> Result<BoundedProcessOutput, CodingError> {
    const MAX_STDERR_BYTES: usize = 64 * 1024;

    let mut command = git_command(sandbox, args);
    command.stdin(Stdio::null());

    let mut child = command.spawn().map_err(CodingError::GitSpawn)?;
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CodingError::InvalidInput("failed to capture git stdout".into()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CodingError::InvalidInput("failed to capture git stderr".into()))?;

    let (stdout_res, stderr_res) = std::thread::scope(|scope| {
        let out_handle = scope.spawn(|| read_bounded(stdout_pipe, max_stdout_bytes));
        let err_handle = scope.spawn(|| read_bounded(stderr_pipe, MAX_STDERR_BYTES));
        let out = out_handle
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("stdout reader thread panicked")));
        let err = err_handle
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("stderr reader thread panicked")));
        (out, err)
    });

    let (stdout, stdout_truncated) = stdout_res?;
    let (stderr, _) = stderr_res?;
    if stdout_truncated {
        let _ = child.kill();
    }
    let status = child.wait()?;

    Ok(BoundedProcessOutput {
        status,
        stdout,
        stdout_truncated,
        stderr,
    })
}

fn read_bounded(mut reader: impl Read, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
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

fn parse_git_status_porcelain_z(raw: &[u8]) -> GitStatusSnapshot {
    let mut snapshot = GitStatusSnapshot {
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
            snapshot.branch = parse_branch_header(&line);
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
}

fn parse_branch_header(header: &str) -> Option<String> {
    let trimmed = header.trim();
    if trimmed.starts_with("HEAD (no branch)") || trimmed.is_empty() {
        return None;
    }
    if let Some(branch) = trimmed.strip_prefix("No commits yet on ") {
        return Some(branch.trim().to_owned());
    }
    if let Some(branch) = trimmed.strip_prefix("Initial commit on ") {
        return Some(branch.trim().to_owned());
    }
    let before_upstream = trimmed.split("...").next().unwrap_or(trimmed);
    let before_ahead = before_upstream
        .split(" [")
        .next()
        .unwrap_or(before_upstream);
    let clean = before_ahead.trim();
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_owned())
    }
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
