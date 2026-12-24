//! Session worktrees and bringing their commits back: merging into the source branch or opening a
//! pull request.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use lilia_platform::process_tree::ProcessTreeGuard;
use lilia_plugin_workspace::WorkspaceSandbox;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::CodingError;
use crate::git::{
    BoundedProcessOutput, DEFAULT_GIT_TIMEOUT_MS, DEFAULT_MAX_GIT_OUTPUT_BYTES, check_git_success,
    ensure_git_repo, git_worktree_add_under, is_inside_work_tree, read_bounded, run_git_bounded,
    run_git_bounded_with_timeout, run_git_with_stdin, run_git_with_stdin_timeout,
    validate_branch_name, validate_remote_name,
};

const MAX_PATH_LIST_BYTES: usize = 32 * 1024 * 1024;
const MAX_INDEX_LIST_BYTES: usize = 256 * 1024 * 1024;
const MAX_FILE_COMPARE_BYTES: usize = 256 * 1024 * 1024;
const MAX_BRANCH_SLUG_CHARS: usize = 48;
/// Killing git while it updates the target directory leaves `index.lock` behind, so this limit only
/// guards against a checkout that never ends.
const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(600);
const GH_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const GH_CREATE_TIMEOUT: Duration = Duration::from_secs(60);

/// Why a project cannot get the requested session worktree.
#[derive(Clone, Debug, Error, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorktreeUnavailable {
    #[error("项目不是 Git 仓库")]
    NotRepository,
    #[error("仓库还没有任何提交")]
    NoCommits,
    /// Without a checked-out branch there is nothing to merge the session back into.
    #[error("当前没有检出分支，无法确定来源分支")]
    DetachedHead,
    #[error("项目目录还没有提交到仓库")]
    ProjectNotCommitted,
    #[error("分支 `{branch}` 已存在")]
    BranchExists { branch: String },
    #[error("分支名 `{branch}` 在 Windows 上无法使用")]
    BranchNameReserved { branch: String },
    #[error("分支 `{start}` 已不存在，再次发送将从 {base} 新建工作树")]
    StartMissing { start: String, base: String },
}

impl WorktreeUnavailable {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotRepository => "coding.worktree_not_repository",
            Self::NoCommits => "coding.worktree_no_commits",
            Self::DetachedHead => "coding.worktree_detached_head",
            Self::ProjectNotCommitted => "coding.worktree_project_not_committed",
            Self::BranchExists { .. } => "coding.worktree_branch_exists",
            Self::BranchNameReserved { .. } => "coding.worktree_branch_name_reserved",
            Self::StartMissing { .. } => "coding.worktree_start_missing",
        }
    }
}

/// Why a merge was refused. The target branch, index and files are unchanged in every case.
#[derive(Clone, Debug, Error, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MergeRejection {
    #[error("合入需要 Git 2.38 或更高版本，当前为 {found}")]
    GitTooOld { found: String },
    /// `actual` is `None` when the target directory has a detached `HEAD`.
    #[error("目标目录当前检出的不是 `{expected}`")]
    TargetNotOnBase {
        expected: String,
        actual: Option<String>,
    },
    #[error("分支 `{branch}` 不存在")]
    SourceMissing { branch: String },
    #[error("目标目录有尚未完成的合并、拣选或还原")]
    OperationInProgress,
    /// Either branch moved after the preflight; carries the current commits.
    #[error("分支在检查后发生了变化，请重新检查")]
    Stale {
        source_commit: String,
        target_commit: String,
    },
    #[error("合入有冲突：{}", files.join("、"))]
    Conflicts { files: Vec<String> },
    #[error("目标目录的未提交改动会被覆盖：{}", files.join("、"))]
    LocalChanges { files: Vec<String> },
}

impl MergeRejection {
    pub fn code(&self) -> &'static str {
        match self {
            Self::GitTooOld { .. } => "coding.merge_git_too_old",
            Self::TargetNotOnBase { .. } => "coding.merge_target_not_on_base",
            Self::SourceMissing { .. } => "coding.merge_source_missing",
            Self::OperationInProgress => "coding.merge_operation_in_progress",
            Self::Stale { .. } => "coding.merge_stale",
            Self::Conflicts { .. } => "coding.merge_conflicts",
            Self::LocalChanges { .. } => "coding.merge_local_changes",
        }
    }
}

/// Branch and commit a new session worktree would start from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorktreeBase {
    pub branch: String,
    pub commit: String,
}

/// A created session worktree. `path` is the root of the whole repository checkout, also when the
/// project directory is a subdirectory of its repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorktree {
    pub path: PathBuf,
    /// The project directory inside `path`.
    pub directory: PathBuf,
    pub branch: String,
    pub base_branch: String,
    pub base_commit: String,
}

/// Content that would be lost, or left only on the session branch, if the worktree went away.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeUnfinished {
    /// Staged, unstaged and untracked paths. A fully untracked directory is one entry ending in
    /// `/`.
    pub uncommitted_files: Vec<String>,
    /// What Git does not report as a change although only the worktree has it: ignored files,
    /// directories that are ignored as a whole (ending in `/`), edits of files that Git was told to
    /// overlook, and submodules with a repository of their own (also ending in `/`).
    pub ignored_files: Vec<String>,
    /// Commits not contained in the base branch; `None` when the base branch no longer exists, in
    /// which case nothing proves that the commits are kept elsewhere.
    pub unmerged_commits: Option<usize>,
    /// Commits the worktree has checked out that its branch does not contain.
    pub commits_off_branch: usize,
}

impl WorktreeUnfinished {
    /// True only when removing the worktree and its branch loses neither edits nor commits. Says
    /// nothing about [`Self::ignored_files`], which cannot be told apart from build output.
    pub fn is_finished(&self) -> bool {
        self.uncommitted_files.is_empty() && self.unmerged_commits == Some(0)
    }
}

/// What merging would do right now. Both commits must be handed back to [`merge_execute`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergePreflight {
    pub source_commit: String,
    pub target_commit: String,
    pub pending_commits: usize,
    pub conflicts: Vec<String>,
    /// Uncommitted, untracked or ignored files in the target directory that the merge would touch.
    pub blocking_files: Vec<String>,
}

impl MergePreflight {
    pub fn can_merge(&self) -> bool {
        self.pending_commits > 0 && self.conflicts.is_empty() && self.blocking_files.is_empty()
    }
}

/// Input of [`merge_execute`]; the expected commits come from the preflight the user confirmed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRequest {
    pub base_branch: String,
    pub source_branch: String,
    pub expected_source: String,
    pub expected_target: String,
    /// Used only when a merge commit is needed; defaults to Git's usual wording.
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeKind {
    AlreadyMerged,
    FastForward,
    MergeCommit,
}

/// Result of a completed merge; `commit` is the target branch's tip afterwards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOutcome {
    pub commit: String,
    pub kind: MergeKind,
}

/// Turns a session title into a local branch name that is valid and not taken.
///
/// Letters of any script are kept. A title without letters or digits becomes `session`. Names are
/// compared without case because branches are files on case-insensitive systems, and a name that
/// would sit above an existing `name/...` branch counts as taken.
pub fn suggest_branch_name(sandbox: &WorkspaceSandbox, title: &str) -> Result<String, CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Err(WorktreeUnavailable::NotRepository.into());
    }
    let output = run_git_bounded(
        sandbox,
        &["for-each-ref", "--format=%(refname)", "refs/heads/"],
        MAX_PATH_LIST_BYTES,
    )?;
    let raw = complete_stdout(output, "git for-each-ref", MAX_PATH_LIST_BYTES)?;
    let existing: Vec<String> = String::from_utf8_lossy(&raw)
        .lines()
        .filter_map(|line| line.strip_prefix("refs/heads/"))
        .map(str::to_lowercase)
        .collect();
    let taken = |name: &str| {
        let name = name.to_lowercase();
        existing.iter().any(|branch| {
            branch
                .strip_prefix(&name)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    };

    let base = branch_slug(title);
    let mut candidate = base.clone();
    let mut serial = 2usize;
    while taken(&candidate) {
        candidate = format!("{base}-{serial}");
        serial += 1;
    }
    Ok(candidate)
}

fn branch_slug(title: &str) -> String {
    let mut slug = String::new();
    let mut length = 0;
    for ch in title.chars() {
        if length == MAX_BRANCH_SLUG_CHARS {
            break;
        }
        if ch.is_alphanumeric() || ch == '_' {
            slug.push(ch.to_ascii_lowercase());
            length += 1;
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
            length += 1;
        }
    }
    let slug = slug.trim_end_matches('-');
    if !slug.chars().any(char::is_alphanumeric) {
        return "session".to_owned();
    }
    // `HEAD` is ambiguous as a branch.
    if slug == "head" || is_device_name(slug) {
        return format!("session-{slug}");
    }
    slug.to_owned()
}

/// Whether Windows takes `name` for a device, with or without an extension, and never for a file.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    let numbered = stem
        .strip_prefix("com")
        .or_else(|| stem.strip_prefix("lpt"))
        .is_some_and(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit());
    numbered || matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
}

/// Reports what a session worktree would be based on, or why the project cannot have one.
pub fn session_worktree_base(
    sandbox: &WorkspaceSandbox,
) -> Result<SessionWorktreeBase, CodingError> {
    if !is_inside_work_tree(sandbox)? {
        return Err(WorktreeUnavailable::NotRepository.into());
    }
    let commit = resolve_commit(sandbox, "HEAD")?.ok_or(WorktreeUnavailable::NoCommits)?;
    let branch = current_branch(sandbox)?.ok_or(WorktreeUnavailable::DetachedHead)?;
    Ok(SessionWorktreeBase { branch, commit })
}

/// Creates a worktree on a new branch at the commit currently checked out in `sandbox`, or at the
/// tip of the branch `start` while that exists. Either way it is based on the current branch.
///
/// `worktrees_dir` must be absolute and is created when missing. An existing branch is refused
/// rather than reused, because its commits would be taken for the session's. Uncommitted changes
/// are not carried over. A failed creation leaves neither the branch nor the directory behind.
pub fn create_session_worktree(
    sandbox: &WorkspaceSandbox,
    worktrees_dir: &Path,
    branch: &str,
    start: Option<&str>,
) -> Result<SessionWorktree, CodingError> {
    let mut base = session_worktree_base(sandbox)?;
    let mut start_commit = base.commit.clone();
    if let Some(start) = start {
        let start = checked_branch_name(sandbox, start)?;
        let Some(commit) = resolve_commit(sandbox, &format!("refs/heads/{start}"))? else {
            return Err(WorktreeUnavailable::StartMissing {
                start,
                base: base.branch,
            }
            .into());
        };
        let shared = run_git_bounded(
            sandbox,
            &["merge-base", &base.commit, &commit],
            DEFAULT_MAX_GIT_OUTPUT_BYTES,
        )?;
        check_git_success(&shared, "git merge-base")?;
        base.commit = stdout_line(&shared);
        start_commit = commit;
    }
    let branch = checked_branch_name(sandbox, branch)?;
    if branch.split('/').any(is_device_name) {
        return Err(WorktreeUnavailable::BranchNameReserved { branch }.into());
    }
    if !worktrees_dir.is_absolute() {
        return Err(CodingError::InvalidInput(
            "worktrees directory must be absolute".into(),
        ));
    }
    let branch_ref = format!("refs/heads/{branch}");
    if resolve_commit(sandbox, &branch_ref)?.is_some() {
        return Err(WorktreeUnavailable::BranchExists { branch }.into());
    }
    let repository = repository_root(sandbox)?;
    let project = sandbox
        .root()
        .strip_prefix(repository.root())
        .unwrap_or(Path::new(""))
        .to_path_buf();
    std::fs::create_dir_all(worktrees_dir)?;
    let path = free_worktree_path(sandbox, worktrees_dir, &branch)?;

    // Creating the branch on its own fails if someone else just did, so cleanup below can only ever
    // delete a branch made here. It also pins the base even if HEAD moves meanwhile.
    let created = run_git_bounded(
        sandbox,
        &["branch", "--no-track", &branch, &start_commit],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&created, "git branch")?;

    let added =
        git_worktree_add_under(sandbox, worktrees_dir, &path, Some(&branch)).and_then(|worktree| {
            let directory = worktree.path.join(&project);
            if directory.is_dir() {
                Ok((worktree.path, directory))
            } else {
                Err(WorktreeUnavailable::ProjectNotCommitted.into())
            }
        });
    match added {
        Ok((path, directory)) => Ok(SessionWorktree {
            path,
            directory,
            branch,
            base_branch: base.branch,
            base_commit: base.commit,
        }),
        Err(error) => {
            // Given twice because an interrupted `worktree add` leaves its entry locked.
            let _ = run_git_bounded_with_timeout(
                sandbox,
                [
                    OsString::from("worktree"),
                    OsString::from("remove"),
                    OsString::from("--force"),
                    OsString::from("--force"),
                    path.into_os_string(),
                ],
                1024,
                CHECKOUT_TIMEOUT,
            );
            let _ = run_git_bounded(
                sandbox,
                &["update-ref", "-d", &branch_ref, &start_commit],
                1024,
            );
            Err(error)
        }
    }
}

/// Git keeps a worktree registered after its directory is gone and then refuses the path, so the names
/// of all registered ones count as taken.
fn free_worktree_path(
    sandbox: &WorkspaceSandbox,
    worktrees_dir: &Path,
    branch: &str,
) -> Result<PathBuf, CodingError> {
    let output = run_git_bounded(
        sandbox,
        &["worktree", "list", "--porcelain"],
        MAX_PATH_LIST_BYTES,
    )?;
    let raw = complete_stdout(output, "git worktree list", MAX_PATH_LIST_BYTES)?;
    let registered: BTreeSet<String> = String::from_utf8_lossy(&raw)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .filter_map(|path| path.rsplit('/').next())
        .map(str::to_lowercase)
        .collect();
    let name: String = branch
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .take(MAX_BRANCH_SLUG_CHARS + 8)
        .collect();
    let mut candidate = name.clone();
    let mut serial = 2usize;
    loop {
        let path = worktrees_dir.join(&candidate);
        if !registered.contains(&candidate.to_lowercase())
            && std::fs::symlink_metadata(&path).is_err()
        {
            return Ok(path);
        }
        candidate = format!("{name}-{serial}");
        serial += 1;
    }
}

/// Reports what is unfinished in a session worktree.
///
/// Commits are counted from both the session branch and whatever the worktree has checked out, so
/// switching branches inside the worktree does not hide any. An error means the state is unknown
/// and must not be read as finished; that includes a directory that is no longer a worktree root.
pub fn worktree_unfinished(
    worktree: &WorkspaceSandbox,
    branch: &str,
    base_branch: &str,
) -> Result<WorktreeUnfinished, CodingError> {
    ensure_git_repo(worktree)?;
    if repository_root(worktree)?.root() != worktree.root() {
        return Err(CodingError::InvalidInput(
            "directory is not the root of a git worktree".into(),
        ));
    }
    let branch = checked_branch_name(worktree, branch)?;
    let base_branch = checked_branch_name(worktree, base_branch)?;
    let uncommitted_files = changed_paths(worktree, "--untracked-files=normal")?
        .iter()
        .map(display_path)
        .collect();
    let mut ignored_files = ignored_files(worktree)?;
    ignored_files.extend(overlooked_content(worktree)?);

    let base_ref = format!("refs/heads/{base_branch}");
    let base_exists = resolve_commit(worktree, &base_ref)?.is_some();
    let branch_ref = format!("refs/heads/{branch}");
    let branch_exists = resolve_commit(worktree, &branch_ref)?.is_some();
    let unmerged_commits = if base_exists {
        let mut args = vec!["rev-list", "--count", "HEAD"];
        if branch_exists {
            args.push(&branch_ref);
        }
        args.extend(["--not", &base_ref, "--"]);
        Some(count_commits(worktree, &args)?)
    } else {
        None
    };
    let mut off_branch = vec!["rev-list", "--count", "HEAD"];
    match (branch_exists, base_exists) {
        (true, _) => off_branch.extend(["--not", &branch_ref]),
        (false, true) => off_branch.extend(["--not", &base_ref]),
        (false, false) => {}
    }
    off_branch.push("--");
    Ok(WorktreeUnfinished {
        uncommitted_files,
        ignored_files,
        unmerged_commits,
        commits_off_branch: count_commits(worktree, &off_branch)?,
    })
}

/// Commits of `base_branch` itself that pushing `branch` would bring to `remote` with it, as far as
/// known from the last contact with `remote`.
pub fn unpublished_base_commits(
    repository: &WorkspaceSandbox,
    branch: &str,
    base_branch: &str,
    remote: &str,
) -> Result<usize, CodingError> {
    let branch_ref = format!("refs/heads/{}", checked_branch_name(repository, branch)?);
    let base_branch = checked_branch_name(repository, base_branch)?;
    let remote = validate_remote_name(remote)?;
    let base_ref = format!("refs/heads/{base_branch}");
    if resolve_commit(repository, &base_ref)?.is_none() {
        return Ok(0);
    }
    let remote_base = format!("refs/remotes/{remote}/{base_branch}");
    let published = if resolve_commit(repository, &remote_base)?.is_some() {
        remote_base
    } else {
        format!("--remotes={remote}")
    };
    let count = |hidden: &[&str]| {
        let mut args = vec!["rev-list", "--count", &branch_ref, "--not"];
        args.extend(hidden);
        args.push("--");
        count_commits(repository, &args)
    };
    let all = count(&[&published])?;
    let own = count(&[&published, &base_ref])?;
    Ok(all.saturating_sub(own))
}

/// Reports what merging `source_branch` into the directory that has `base_branch` checked out would
/// do, without changing its files, index or any ref.
pub fn merge_preflight(
    target: &WorkspaceSandbox,
    base_branch: &str,
    source_branch: &str,
) -> Result<MergePreflight, CodingError> {
    Ok(inspect_merge(target, base_branch, source_branch)?.report)
}

struct MergeInspection {
    root: WorkspaceSandbox,
    base_ref: String,
    source_branch: String,
    report: MergePreflight,
    merged_tree: String,
    changes: TreeChanges,
}

fn inspect_merge(
    target: &WorkspaceSandbox,
    base_branch: &str,
    source_branch: &str,
) -> Result<MergeInspection, CodingError> {
    ensure_git_repo(target)?;
    require_merge_tree(target)?;
    // Git reports paths from the repository root, while the project may be a subdirectory of it.
    let root = repository_root(target)?;
    let base_branch = checked_branch_name(&root, base_branch)?;
    let source_branch = checked_branch_name(&root, source_branch)?;
    let actual = current_branch(&root)?;
    if actual.as_deref() != Some(base_branch.as_str()) {
        return Err(MergeRejection::TargetNotOnBase {
            expected: base_branch,
            actual,
        }
        .into());
    }
    if operation_in_progress(&root)? {
        return Err(MergeRejection::OperationInProgress.into());
    }
    let base_ref = format!("refs/heads/{base_branch}");
    let target_commit = resolve_commit(&root, &base_ref)?.ok_or(WorktreeUnavailable::NoCommits)?;
    let source_commit = resolve_commit(&root, &format!("refs/heads/{source_branch}"))?.ok_or(
        MergeRejection::SourceMissing {
            branch: source_branch.clone(),
        },
    )?;
    let pending_commits = count_commits(
        &root,
        &[
            "rev-list",
            "--count",
            &source_commit,
            "--not",
            &target_commit,
            "--",
        ],
    )?;

    let mut inspection = MergeInspection {
        root,
        base_ref,
        source_branch,
        report: MergePreflight {
            source_commit,
            target_commit,
            pending_commits,
            conflicts: Vec::new(),
            blocking_files: Vec::new(),
        },
        merged_tree: String::new(),
        changes: TreeChanges::default(),
    };
    if pending_commits > 0 {
        let report = &mut inspection.report;
        (inspection.merged_tree, report.conflicts) = merge_trees(
            &inspection.root,
            &report.target_commit,
            &report.source_commit,
        )?;
        inspection.changes = TreeChanges::between(
            &inspection.root,
            &report.target_commit,
            &inspection.merged_tree,
        )?;
        report.blocking_files = blocking_files(&inspection.root, &inspection.changes)?;
    }
    Ok(inspection)
}

/// Merges as confirmed by the user, refusing when either branch moved since the preflight.
///
/// Uses a fast-forward when possible. Uncommitted changes that the merge does not touch stay as
/// they are, and staged ones stay staged without entering the merge commit. Merge hooks do not run.
/// A failure part-way is undone; if a file cannot be put back safely, for example because it was
/// edited at the same moment, the result is [`CodingError::MergeRollbackIncomplete`].
///
/// Only commits are merged: check [`worktree_unfinished`] before removing the worktree.
pub fn merge_execute(
    target: &WorkspaceSandbox,
    request: &MergeRequest,
) -> Result<MergeOutcome, CodingError> {
    let inspection = inspect_merge(target, &request.base_branch, &request.source_branch)?;
    let MergeInspection {
        root,
        base_ref,
        report,
        changes,
        ..
    } = &inspection;
    let old = report.target_commit.as_str();
    if report.source_commit != request.expected_source || old != request.expected_target {
        return Err(MergeRejection::Stale {
            source_commit: report.source_commit.clone(),
            target_commit: report.target_commit.clone(),
        }
        .into());
    }
    if report.pending_commits == 0 {
        return Ok(MergeOutcome {
            commit: report.target_commit.clone(),
            kind: MergeKind::AlreadyMerged,
        });
    }
    if !report.conflicts.is_empty() {
        return Err(MergeRejection::Conflicts {
            files: report.conflicts.clone(),
        }
        .into());
    }
    if !report.blocking_files.is_empty() {
        return Err(MergeRejection::LocalChanges {
            files: report.blocking_files.clone(),
        }
        .into());
    }

    let behind = count_commits(
        root,
        &[
            "rev-list",
            "--count",
            old,
            "--not",
            &report.source_commit,
            "--",
        ],
    )?;
    let (new, kind) = if behind == 0 {
        (report.source_commit.clone(), MergeKind::FastForward)
    } else {
        (
            write_merge_commit(&inspection, request.message.as_deref())?,
            MergeKind::MergeCommit,
        )
    };

    // read-tree trusts the index's file stats; stale ones look like local edits.
    refresh_index(root)?;
    let dry_run = run_git_bounded(
        root,
        &["read-tree", "-n", "-m", "-u", old, &new],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )?;
    check_git_success(&dry_run, "git read-tree -n -m -u")?;

    let before = DiskState::capture(root, changes);
    if let Err(error) = switch_tree(root, old, &new) {
        return Err(finish_rollback(
            error,
            undo_partial_checkout(root, changes, &before, &new),
        ));
    }
    let moved = run_git_bounded(
        root,
        &[
            "update-ref",
            "-m",
            &format!("merge {}: LiliaCode", inspection.source_branch),
            base_ref,
            &new,
            old,
        ],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
    )
    .and_then(|output| check_git_success(&output, "git update-ref"));
    if let Err(error) = moved {
        // A timeout can hit after the ref was already written.
        if resolve_commit(root, base_ref).ok().flatten().as_deref() != Some(new.as_str()) {
            let undone = refresh_index(root)
                .and_then(|()| switch_tree(root, &new, old))
                .map_err(|_| changes.paths().map(display_path).collect::<Vec<_>>());
            return Err(finish_rollback(error, undone));
        }
    }
    Ok(MergeOutcome { commit: new, kind })
}

fn finish_rollback(error: CodingError, undone: Result<(), Vec<String>>) -> CodingError {
    match undone {
        Ok(()) => error,
        Err(files) => CodingError::MergeRollbackIncomplete {
            files,
            reason: error.to_string(),
        },
    }
}

fn write_merge_commit(
    inspection: &MergeInspection,
    message: Option<&str>,
) -> Result<String, CodingError> {
    let report = &inspection.report;
    let message = message
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map_or_else(
            || format!("Merge branch '{}'", inspection.source_branch),
            str::to_owned,
        );
    let mut args = vec![
        "commit-tree",
        "-p",
        &report.target_commit,
        "-p",
        &report.source_commit,
    ];
    // Unlike `git commit`, commit-tree ignores this setting on its own.
    if config_enabled(&inspection.root, "commit.gpgSign")? {
        args.push("-S");
    }
    args.push(&inspection.merged_tree);
    let output = run_git_with_stdin(&inspection.root, &args, format!("{message}\n").as_bytes())?;
    check_git_success(&output, "git commit-tree")?;
    Ok(stdout_line(&output))
}

fn switch_tree(root: &WorkspaceSandbox, from: &str, to: &str) -> Result<(), CodingError> {
    let output = run_git_bounded_with_timeout(
        root,
        ["read-tree", "-m", "-u", from, to],
        DEFAULT_MAX_GIT_OUTPUT_BYTES,
        CHECKOUT_TIMEOUT,
    )?;
    check_git_success(&output, "git read-tree -m -u")
}

fn refresh_index(root: &WorkspaceSandbox) -> Result<(), CodingError> {
    // Exits non-zero merely because some file has local changes.
    run_git_bounded_with_timeout(
        root,
        ["update-index", "-q", "--refresh"],
        MAX_PATH_LIST_BYTES,
        CHECKOUT_TIMEOUT,
    )
    .map(|_| ())
}

/// Paths that differ between two trees, as raw repository-relative bytes.
#[derive(Default)]
struct TreeChanges {
    added: BTreeSet<Vec<u8>>,
    /// Modified or deleted: present in the old tree.
    replaced: BTreeSet<Vec<u8>>,
    deleted: BTreeSet<Vec<u8>>,
}

impl TreeChanges {
    fn between(root: &WorkspaceSandbox, old: &str, new: &str) -> Result<Self, CodingError> {
        let output = run_git_bounded(
            root,
            &[
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--name-status",
                old,
                new,
            ],
            MAX_PATH_LIST_BYTES,
        )?;
        let raw = complete_stdout(output, "git diff-tree", MAX_PATH_LIST_BYTES)?;
        let mut changes = Self::default();
        let mut fields = raw.split(|byte| *byte == 0);
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            let path = path.to_vec();
            match status.first() {
                Some(b'A') => {
                    changes.added.insert(path);
                }
                Some(b'D') => {
                    changes.deleted.insert(path.clone());
                    changes.replaced.insert(path);
                }
                _ => {
                    changes.replaced.insert(path);
                }
            }
        }
        Ok(changes)
    }

    fn paths(&self) -> impl Iterator<Item = &Vec<u8>> {
        self.added.iter().chain(&self.replaced)
    }

    /// True when `path` is a changed path, lies below one, or is a parent of one.
    fn touches(&self, path: &[u8]) -> bool {
        let mut below = path.to_vec();
        below.push(b'/');
        [&self.added, &self.replaced].into_iter().any(|set| {
            set.contains(path)
                || ancestors(path).any(|parent| set.contains(parent))
                || set
                    .range(below.clone()..)
                    .next()
                    .is_some_and(|next| next.starts_with(&below))
        })
    }
}

fn ancestors(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'/')
        .map(|(index, _)| &path[..index])
}

fn blocking_files(
    root: &WorkspaceSandbox,
    changes: &TreeChanges,
) -> Result<Vec<String>, CodingError> {
    let mut blocked: BTreeSet<Vec<u8>> = changed_paths(root, "--untracked-files=no")?
        .into_iter()
        .filter(|path| changes.touches(path))
        .collect();

    // Untracked files are looked up on disk because git overwrites the ignored ones silently.
    let ignore_case = config_enabled(root, "core.ignoreCase")?;
    let fold = |path: &[u8]| String::from_utf8_lossy(path).to_lowercase();
    let deleted_folded: BTreeSet<String> = if ignore_case {
        changes.deleted.iter().map(|path| fold(path)).collect()
    } else {
        BTreeSet::new()
    };
    let leaves = |path: &[u8]| {
        changes.deleted.contains(path) || (ignore_case && deleted_folded.contains(&fold(path)))
    };
    for path in &changes.added {
        let blocking_parent = ancestors(path).find(|parent| {
            std::fs::symlink_metadata(disk_path(root, parent)).is_ok_and(|meta| !meta.is_dir())
        });
        if let Some(parent) = blocking_parent {
            if !leaves(parent) {
                blocked.insert(parent.to_vec());
            }
            continue;
        }
        match std::fs::symlink_metadata(disk_path(root, path)) {
            Ok(meta) if meta.is_dir() => {
                if let Some(kept) = first_remaining_file(root, path, &leaves)? {
                    blocked.insert(kept);
                }
            }
            Ok(_) if !leaves(path) => {
                blocked.insert(path.clone());
            }
            _ => {}
        }
    }
    Ok(blocked.iter().map(display_path).collect())
}

fn first_remaining_file(
    root: &WorkspaceSandbox,
    dir: &[u8],
    leaves: &dyn Fn(&[u8]) -> bool,
) -> Result<Option<Vec<u8>>, CodingError> {
    let mut pending = vec![dir.to_vec()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(disk_path(root, &dir))? {
            let entry = entry?;
            let mut path = dir.clone();
            path.push(b'/');
            path.extend(entry.file_name().as_encoded_bytes());
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else if !leaves(&path) {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

/// What existed on disk before the checkout, so undoing it neither materialises files that a sparse
/// checkout had left out nor deletes directories that were already there.
struct DiskState {
    present: BTreeSet<Vec<u8>>,
    missing_dirs: BTreeSet<Vec<u8>>,
}

impl DiskState {
    fn capture(root: &WorkspaceSandbox, changes: &TreeChanges) -> Self {
        let exists = |path: &[u8]| std::fs::symlink_metadata(disk_path(root, path)).is_ok();
        Self {
            present: changes
                .replaced
                .iter()
                .filter(|path| exists(path))
                .cloned()
                .collect(),
            missing_dirs: changes
                .added
                .iter()
                .flat_map(|path| ancestors(path))
                .filter(|dir| !exists(dir))
                .map(<[u8]>::to_vec)
                .collect(),
        }
    }
}

/// Undoes a checkout that stopped before the index was replaced: the index still describes the old
/// tree, only files differ. Files whose content did not come from the merge are left alone and
/// returned.
fn undo_partial_checkout(
    root: &WorkspaceSandbox,
    changes: &TreeChanges,
    before: &DiskState,
    new: &str,
) -> Result<(), Vec<String>> {
    let mut kept = BTreeSet::new();
    for path in &changes.added {
        let disk = disk_path(root, path);
        match std::fs::symlink_metadata(&disk) {
            Ok(meta) if !meta.is_dir() => {
                let undone =
                    written_by_merge(root, new, path) && std::fs::remove_file(&disk).is_ok();
                if !undone {
                    kept.insert(path.clone());
                }
            }
            _ => {}
        }
    }
    for dir in before.missing_dirs.iter().rev() {
        // Fails, as intended, when something else has been put there.
        let _ = std::fs::remove_dir(disk_path(root, dir));
    }

    let dirty = |root| {
        changed_paths(root, "--untracked-files=no").map(|paths| {
            paths
                .into_iter()
                .filter(|path| before.present.contains(path))
                .collect::<BTreeSet<_>>()
        })
    };
    // Line-ending and filter rules come from `.gitattributes`, so those files go first.
    let mut batches: BTreeMap<bool, Vec<u8>> = BTreeMap::new();
    for path in dirty(root).unwrap_or_else(|_| before.present.clone()) {
        let missing = std::fs::symlink_metadata(disk_path(root, &path)).is_err();
        if missing || written_by_merge(root, new, &path) {
            let batch = batches
                .entry(!path.ends_with(b".gitattributes"))
                .or_default();
            batch.extend(&path);
            batch.push(0);
        }
    }
    for list in batches.values() {
        let _ = run_git_with_stdin_timeout(
            root,
            &["checkout-index", "-f", "-z", "--stdin"],
            list,
            CHECKOUT_TIMEOUT,
        );
    }
    kept.extend(dirty(root).unwrap_or_else(|_| before.present.clone()));
    if kept.is_empty() {
        Ok(())
    } else {
        Err(kept.iter().map(display_path).collect())
    }
}

/// True when the file holds the merged content or the beginning of it, as an interrupted write
/// leaves behind.
fn written_by_merge(root: &WorkspaceSandbox, new: &str, path: &[u8]) -> bool {
    let disk = disk_path(root, path);
    let Ok(meta) = std::fs::symlink_metadata(&disk) else {
        return false;
    };
    let (mode, current) = if meta.is_symlink() {
        let link = std::fs::read_link(&disk).map(|to| to.as_os_str().as_encoded_bytes().to_vec());
        ("blob", link)
    } else {
        ("--filters", std::fs::read(&disk))
    };
    let mut object = OsString::from(format!("{new}:"));
    object.push(git_path(path));
    let expected = run_git_bounded_with_timeout(
        root,
        [OsString::from("cat-file"), OsString::from(mode), object],
        MAX_FILE_COMPARE_BYTES,
        Duration::from_millis(DEFAULT_GIT_TIMEOUT_MS),
    );
    match (current, expected) {
        (Ok(current), Ok(expected)) => {
            expected.status.success() && expected.stdout.starts_with(&current)
        }
        _ => false,
    }
}

fn merge_trees(
    root: &WorkspaceSandbox,
    target: &str,
    source: &str,
) -> Result<(String, Vec<String>), CodingError> {
    let output = run_git_bounded(
        root,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            target,
            source,
        ],
        MAX_PATH_LIST_BYTES,
    )?;
    if output.stdout_truncated {
        return Err(CodingError::OutputTooLarge {
            limit: MAX_PATH_LIST_BYTES,
        });
    }
    // Exit code 1 is a conflicted but complete result; anything above is a failure.
    if output.status.code() != Some(1) {
        check_git_success(&output, "git merge-tree --write-tree")?;
    }
    let mut fields = output.stdout.split(|byte| *byte == 0);
    let tree = String::from_utf8_lossy(fields.next().unwrap_or_default())
        .trim()
        .to_owned();
    let conflicts: Vec<String> = fields
        .filter(|path| !path.is_empty())
        .map(display_path)
        .collect();
    let conflicted = !output.status.success();
    if tree.is_empty() || conflicted == conflicts.is_empty() {
        return Err(CodingError::GitFailed {
            command: "git merge-tree --write-tree".to_owned(),
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok((tree, conflicts))
}

fn require_merge_tree(sandbox: &WorkspaceSandbox) -> Result<(), CodingError> {
    let output = run_git_bounded(sandbox, &["version"], 1024)?;
    check_git_success(&output, "git version")?;
    let found = stdout_line(&output);
    if supports_merge_tree(&found) {
        Ok(())
    } else {
        Err(MergeRejection::GitTooOld { found }.into())
    }
}

fn supports_merge_tree(version: &str) -> bool {
    let mut parts = version
        .trim_start_matches("git version ")
        .split('.')
        .map_while(|part| part.parse::<u32>().ok());
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (2, 38)
}

fn operation_in_progress(root: &WorkspaceSandbox) -> Result<bool, CodingError> {
    for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
        let output = run_git_bounded(root, &["rev-parse", "--git-path", name], 64 * 1024)?;
        check_git_success(&output, "git rev-parse --git-path")?;
        if root.root().join(stdout_line(&output)).exists() {
            return Ok(true);
        }
    }
    let unmerged = run_git_bounded(root, &["ls-files", "--unmerged", "-z"], MAX_PATH_LIST_BYTES)?;
    check_git_success(&unmerged, "git ls-files --unmerged")?;
    Ok(!unmerged.stdout.is_empty())
}

fn repository_root(sandbox: &WorkspaceSandbox) -> Result<WorkspaceSandbox, CodingError> {
    let output = run_git_bounded(sandbox, &["rev-parse", "--show-toplevel"], 64 * 1024)?;
    check_git_success(&output, "git rev-parse --show-toplevel")?;
    let raw = output
        .stdout
        .strip_suffix(b"\n")
        .unwrap_or(output.stdout.as_slice());
    Ok(WorkspaceSandbox::new(PathBuf::from(git_path(raw)))?)
}

/// `None` when `HEAD` is detached.
fn current_branch(sandbox: &WorkspaceSandbox) -> Result<Option<String>, CodingError> {
    let output = run_git_bounded(sandbox, &["symbolic-ref", "--quiet", "HEAD"], 64 * 1024)?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    check_git_success(&output, "git symbolic-ref HEAD")?;
    Ok(stdout_line(&output)
        .strip_prefix("refs/heads/")
        .map(str::to_owned))
}

/// `None` when `revision` does not exist.
fn resolve_commit(
    sandbox: &WorkspaceSandbox,
    revision: &str,
) -> Result<Option<String>, CodingError> {
    let spec = format!("{revision}^{{commit}}");
    let output = run_git_bounded(
        sandbox,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
        1024,
    )?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    check_git_success(&output, "git rev-parse --verify")?;
    Ok(Some(stdout_line(&output)))
}

fn checked_branch_name(sandbox: &WorkspaceSandbox, branch: &str) -> Result<String, CodingError> {
    let name = validate_branch_name(branch)?;
    let full = format!("refs/heads/{name}");
    let output = run_git_bounded(sandbox, &["check-ref-format", &full], 1024)?;
    if !output.status.success() || name == "HEAD" {
        return Err(CodingError::InvalidInput(format!(
            "invalid git branch name `{branch}`"
        )));
    }
    Ok(name)
}

fn count_commits(sandbox: &WorkspaceSandbox, args: &[&str]) -> Result<usize, CodingError> {
    let output = run_git_bounded(sandbox, args, 1024)?;
    check_git_success(&output, "git rev-list --count")?;
    let text = stdout_line(&output);
    text.parse().map_err(|_| CodingError::GitFailed {
        command: "git rev-list --count".to_owned(),
        code: output.status.code(),
        stderr: format!("unexpected output `{text}`"),
    })
}

fn config_enabled(sandbox: &WorkspaceSandbox, key: &str) -> Result<bool, CodingError> {
    let output = run_git_bounded(sandbox, &["config", "--type=bool", "--get", key], 1024)?;
    Ok(output.status.success() && stdout_line(&output) == "true")
}

/// Repository-relative paths that differ from `HEAD`, a rename counting as both of its paths.
fn changed_paths(root: &WorkspaceSandbox, untracked: &str) -> Result<Vec<Vec<u8>>, CodingError> {
    let output = run_git_bounded(
        root,
        &["status", "--porcelain=v1", "-z", "--no-renames", untracked],
        MAX_PATH_LIST_BYTES,
    )?;
    let raw = complete_stdout(output, "git status --porcelain=v1 -z", MAX_PATH_LIST_BYTES)?;
    Ok(raw
        .split(|byte| *byte == 0)
        .filter_map(|entry| entry.get(3..))
        .map(<[u8]>::to_vec)
        .collect())
}

fn ignored_files(root: &WorkspaceSandbox) -> Result<Vec<String>, CodingError> {
    let output = run_git_bounded(
        root,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
        ],
        MAX_PATH_LIST_BYTES,
    )?;
    let raw = complete_stdout(output, "git ls-files --ignored", MAX_PATH_LIST_BYTES)?;
    Ok(raw
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(display_path)
        .collect())
}

/// Submodules with a repository of their own, and files that differ from the index although Git was
/// told not to look at them (`assume-unchanged` and `skip-worktree`).
fn overlooked_content(root: &WorkspaceSandbox) -> Result<Vec<String>, CodingError> {
    let output = run_git_bounded(root, &["ls-files", "-v", "-s", "-z"], MAX_INDEX_LIST_BYTES)?;
    let raw = complete_stdout(output, "git ls-files -v -s", MAX_INDEX_LIST_BYTES)?;
    let mut found = Vec::new();
    let mut to_hash = Vec::new();
    for entry in raw.split(|byte| *byte == 0) {
        // `<tag> <mode> <object> <stage>\t<path>`; a lower case tag means `assume-unchanged`.
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let (head, path) = (String::from_utf8_lossy(&entry[..tab]), &entry[tab + 1..]);
        let mut head = head.split(' ');
        let (Some(tag), Some(mode), Some(object)) = (head.next(), head.next(), head.next()) else {
            continue;
        };
        if mode == "160000" {
            if std::fs::symlink_metadata(disk_path(root, path).join(".git")).is_ok() {
                found.push(format!("{}/", display_path(path)));
            }
            continue;
        }
        let overlooked =
            tag.eq_ignore_ascii_case("s") || tag.bytes().all(|b| b.is_ascii_lowercase());
        if !overlooked {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(disk_path(root, path)) else {
            continue;
        };
        let hashable = metadata.is_file()
            && mode != "120000"
            && !path.contains(&b'\n')
            && !path.starts_with(b"\"");
        if hashable {
            to_hash.push((path, object.to_owned()));
        } else {
            found.push(display_path(path));
        }
    }
    if to_hash.is_empty() {
        return Ok(found);
    }
    let mut input = Vec::new();
    for (path, _) in &to_hash {
        input.extend_from_slice(path);
        input.push(b'\n');
    }
    let output = run_git_with_stdin(root, &["hash-object", "--stdin-paths"], &input)?;
    check_git_success(&output, "git hash-object --stdin-paths")?;
    let hashes = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut hashes = hashes.lines();
    for (path, object) in to_hash {
        if hashes.next() != Some(object.as_str()) {
            found.push(display_path(path));
        }
    }
    Ok(found)
}

fn complete_stdout(
    output: BoundedProcessOutput,
    command: &str,
    limit: usize,
) -> Result<Vec<u8>, CodingError> {
    // Checked first: git is killed once the limit is reached and then also reports a failure.
    if output.stdout_truncated {
        return Err(CodingError::OutputTooLarge { limit });
    }
    check_git_success(&output, command)?;
    Ok(output.stdout)
}

fn stdout_line(output: &BoundedProcessOutput) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn display_path(path: impl AsRef<[u8]>) -> String {
    String::from_utf8_lossy(path.as_ref()).into_owned()
}

/// Git paths are arbitrary bytes on Unix and UTF-8 on Windows.
fn git_path(path: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(path).to_os_string()
    }
    #[cfg(not(unix))]
    {
        OsString::from(display_path(path))
    }
}

fn disk_path(root: &WorkspaceSandbox, path: &[u8]) -> PathBuf {
    // Joined per component: verbatim Windows paths do not accept `/`.
    let mut disk = root.root().to_path_buf();
    disk.extend(path.split(|byte| *byte == b'/').map(git_path));
    disk
}

/// Whether a pull request can be opened for a remote; anything but `Available` hides the option.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PullRequestSupport {
    Available {
        host: String,
    },
    NotInstalled,
    NotSignedIn {
        host: String,
    },
    /// The remote is missing or does not point to a hosted `owner/repo`.
    UnsupportedRemote,
}

/// A pull request inside the repository `remote` points to; `head` must already be pushed there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestDraft {
    pub remote: String,
    pub title: String,
    pub body: String,
    pub base: String,
    pub head: String,
}

/// The user's own GitHub CLI. Every call is non-interactive and bounded in time.
#[derive(Clone, Debug)]
pub struct GhCli {
    program: Option<PathBuf>,
}

/// An open pull request; `created` is false when it already existed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    pub url: String,
    pub created: bool,
}

fn last_url(output: &str) -> Option<String> {
    output
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with("https://") || line.starts_with("http://"))
        .map(str::to_owned)
}

impl GhCli {
    /// Finds `gh` on `PATH`, plus the usual install locations that apps started from a desktop
    /// session do not have on it. Relative `PATH` entries are skipped so that a repository cannot
    /// supply the executable.
    pub fn discover() -> Self {
        let name = format!("gh{}", std::env::consts::EXE_SUFFIX);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut directories: Vec<PathBuf> = std::env::split_paths(&path).collect();
        if cfg!(unix) {
            directories.extend(["/usr/local/bin", "/opt/homebrew/bin"].map(PathBuf::from));
        }
        Self {
            program: directories
                .into_iter()
                .filter(|directory| directory.is_absolute())
                .map(|directory| directory.join(&name))
                .find(|candidate| candidate.is_file()),
        }
    }

    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: Some(program.into()),
        }
    }

    /// Checks for a stored login without contacting the host, so an expired login still counts as
    /// signed in and only fails when the pull request is created.
    pub fn support(
        &self,
        sandbox: &WorkspaceSandbox,
        remote: &str,
    ) -> Result<PullRequestSupport, CodingError> {
        let Some(program) = self.program.as_deref() else {
            return Ok(PullRequestSupport::NotInstalled);
        };
        let Some(repository) = hosted_remote(sandbox, remote)? else {
            return Ok(PullRequestSupport::UnsupportedRemote);
        };
        let host = repository.host;
        let args = ["auth", "token", "--hostname", &host].map(str::to_owned);
        match run_gh(
            program,
            sandbox,
            &args,
            None,
            "gh auth token",
            GH_AUTH_TIMEOUT,
        ) {
            Ok(_) => Ok(PullRequestSupport::Available { host }),
            Err(CodingError::GhFailed { .. }) => Ok(PullRequestSupport::NotSignedIn { host }),
            Err(CodingError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(PullRequestSupport::NotInstalled)
            }
            Err(error) => Err(error),
        }
    }

    /// Creates the pull request, unless one is already open for the branch. Does not push.
    pub fn create_pull_request(
        &self,
        sandbox: &WorkspaceSandbox,
        draft: &PullRequestDraft,
    ) -> Result<PullRequest, CodingError> {
        const LABEL: &str = "gh pr create";
        let title = draft.title.trim();
        if title.is_empty() || title.contains('\0') {
            return Err(CodingError::InvalidInput(
                "pull request title must be non-empty without null bytes".into(),
            ));
        }
        let base = checked_branch_name(sandbox, &draft.base)?;
        let head = checked_branch_name(sandbox, &draft.head)?;
        let repository = hosted_remote(sandbox, &draft.remote)?.ok_or_else(|| {
            CodingError::InvalidInput("remote does not point to a hosted repository".into())
        })?;
        let program = self
            .program
            .as_deref()
            .ok_or_else(|| CodingError::from(std::io::Error::from(std::io::ErrorKind::NotFound)))?;
        let repository = format!(
            "--repo={}/{}/{}",
            repository.host, repository.owner, repository.name
        );
        let open = run_gh(
            program,
            sandbox,
            &[
                "pr",
                "list",
                &repository,
                &format!("--base={base}"),
                &format!("--head={head}"),
                "--state=open",
                "--json=url,isCrossRepository",
                "--jq=.[] | select(.isCrossRepository | not) | .url",
            ]
            .map(str::to_owned),
            None,
            "gh pr list",
            GH_CREATE_TIMEOUT,
        )?;
        if let Some(url) = last_url(&open) {
            return Ok(PullRequest {
                url,
                created: false,
            });
        }
        // `--flag=value` keeps a leading `-` from being read as another flag, and the body goes
        // through stdin because Windows limits the length of a command line.
        let args = [
            "pr".to_owned(),
            "create".to_owned(),
            repository,
            format!("--base={base}"),
            format!("--head={head}"),
            format!("--title={title}"),
            "--body-file=-".to_owned(),
        ];
        let stdout = run_gh(
            program,
            sandbox,
            &args,
            Some(draft.body.as_bytes()),
            LABEL,
            GH_CREATE_TIMEOUT,
        )?;
        last_url(&stdout)
            .map(|url| PullRequest { url, created: true })
            .ok_or_else(|| CodingError::GhFailed {
                command: LABEL.to_owned(),
                code: Some(0),
                stderr: "no pull request URL in the output".to_owned(),
            })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct HostedRepository {
    host: String,
    owner: String,
    name: String,
}

fn hosted_remote(
    sandbox: &WorkspaceSandbox,
    remote: &str,
) -> Result<Option<HostedRepository>, CodingError> {
    ensure_git_repo(sandbox)?;
    let remote = validate_remote_name(remote)?;
    let output = run_git_bounded(sandbox, &["remote", "get-url", "--", &remote], 64 * 1024)?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(parse_hosted_remote(&stdout_line(&output)))
}

fn parse_hosted_remote(raw: &str) -> Option<HostedRepository> {
    let (host, path) = if raw.contains("://") {
        let url = url::Url::parse(raw).ok()?;
        if !matches!(url.scheme(), "https" | "http" | "ssh" | "git" | "git+ssh") {
            return None;
        }
        (url.host_str()?.to_owned(), url.path().to_owned())
    } else {
        let (authority, path) = raw.split_once(':')?;
        let host = authority.rsplit('@').next()?;
        // A single letter is a Windows drive, a slash a local path that contains a colon.
        if host.len() < 2 || authority.contains(['/', '\\']) {
            return None;
        }
        (host.to_owned(), path.to_owned())
    };
    let path = path.trim_matches('/');
    let (owner, name) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    let host = host.to_ascii_lowercase();
    if owner.is_empty() || name.is_empty() || name.contains('/') || host.starts_with('-') {
        return None;
    }
    Some(HostedRepository {
        // GitHub's SSH-over-443 endpoint; the login belongs to the main host.
        host: if host == "ssh.github.com" {
            "github.com".to_owned()
        } else {
            host
        },
        owner: owner.to_owned(),
        name: name.to_owned(),
    })
}

fn run_gh(
    program: &Path,
    sandbox: &WorkspaceSandbox,
    args: &[String],
    stdin: Option<&[u8]>,
    label: &str,
    timeout: Duration,
) -> Result<String, CodingError> {
    const MAX_GH_OUTPUT_BYTES: usize = 64 * 1024;
    let mut command = Command::new(program);
    command
        .current_dir(sandbox.root())
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_COLOR", "1")
        .env_remove("GH_FORCE_TTY")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("GH_DEBUG")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    ProcessTreeGuard::configure_command(&mut command, true);
    let mut child = command.spawn()?;
    let mut tree_guard = ProcessTreeGuard::attach(&child);

    if let (Some(mut pipe), Some(bytes)) = (child.stdin.take(), stdin.map(<[u8]>::to_vec)) {
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }
    let (out_tx, out_rx) = mpsc::channel();
    if let Some(pipe) = child.stdout.take() {
        std::thread::spawn(move || out_tx.send(read_bounded(pipe, MAX_GH_OUTPUT_BYTES)));
    }
    let (err_tx, err_rx) = mpsc::channel();
    if let Some(pipe) = child.stderr.take() {
        std::thread::spawn(move || err_tx.send(read_bounded(pipe, MAX_GH_OUTPUT_BYTES)));
    }

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            tree_guard.terminate();
            let _ = child.kill();
            let _ = child.wait();
            return Err(CodingError::GhFailed {
                command: label.to_owned(),
                code: None,
                stderr: format!("timed out after {}s", timeout.as_secs()),
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let text = |rx: mpsc::Receiver<std::io::Result<(Vec<u8>, bool)>>| {
        rx.recv_timeout(Duration::from_secs(2))
            .ok()
            .and_then(Result::ok)
            .map(|(bytes, _)| String::from_utf8_lossy(&bytes).trim().to_owned())
            .unwrap_or_default()
    };
    let stdout = text(out_rx);
    let stderr = text(err_rx);
    tree_guard.terminate();
    if !status.success() {
        return Err(CodingError::GhFailed {
            command: label.to_owned(),
            code: status.code(),
            stderr,
        });
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use crate::git::git_worktree_remove_under;
    use std::fs;

    use tempfile::{TempDir, tempdir};

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned()
    }

    fn write(dir: &Path, path: &str, content: &str) {
        let file = dir.join(path);
        fs::create_dir_all(file.parent().expect("parent")).expect("create parent");
        fs::write(file, content).expect("write file");
    }

    fn commit(dir: &Path, path: &str, content: &str) -> String {
        write(dir, path, content);
        git(dir, &["add", "--", path]);
        git(dir, &["commit", "-m", path]);
        git(dir, &["rev-parse", "HEAD"])
    }

    struct Project {
        repo: TempDir,
        home: TempDir,
    }

    impl Project {
        fn new() -> Self {
            let project = Self {
                repo: tempdir().expect("repo"),
                home: tempdir().expect("home"),
            };
            let dir = project.dir();
            git(dir, &["init", "-b", "main"]);
            for (key, value) in [
                ("user.name", "Lilia Test"),
                ("user.email", "lilia@example.com"),
                ("commit.gpgSign", "false"),
                ("core.autocrlf", "false"),
            ] {
                git(dir, &["config", key, value]);
            }
            commit(dir, "shared.txt", "base\n");
            commit(dir, "other.txt", "other\n");
            project
        }

        fn dir(&self) -> &Path {
            self.repo.path()
        }

        fn sandbox(&self) -> WorkspaceSandbox {
            WorkspaceSandbox::new(self.dir()).expect("sandbox")
        }

        fn worktree(&self, branch: &str) -> SessionWorktree {
            create_session_worktree(&self.sandbox(), &self.home.path().join("wt"), branch, None)
                .expect("create worktree")
        }

        /// Branch, index and tracked file state that a refused merge must not alter.
        fn state(&self) -> [String; 4] {
            [
                git(self.dir(), &["rev-parse", "refs/heads/main", "HEAD"]),
                git(self.dir(), &["ls-files", "--stage"]),
                git(self.dir(), &["status", "--porcelain", "-uall", "--ignored"]),
                git(self.dir(), &["diff"]),
            ]
        }

        fn request(&self, source: &str) -> MergeRequest {
            let report = merge_preflight(&self.sandbox(), "main", source).expect("preflight");
            MergeRequest {
                base_branch: "main".into(),
                source_branch: source.into(),
                expected_source: report.source_commit,
                expected_target: report.target_commit,
                message: None,
            }
        }

        fn rejection(&self, request: &MergeRequest) -> MergeRejection {
            let before = self.state();
            let error = merge_execute(&self.sandbox(), request).expect_err("merge refused");
            assert_eq!(self.state(), before);
            match error {
                CodingError::MergeRejected(rejection) => rejection,
                other => panic!("unexpected error: {other}"),
            }
        }
    }

    #[test]
    fn second_worktree_editing_the_same_file_conflicts_without_touching_the_target() {
        let project = Project::new();
        let first = project.worktree("first");
        let second = project.worktree("second");
        assert_eq!(first.base_branch, "main");
        assert_eq!(
            first.base_commit,
            git(project.dir(), &["rev-parse", "main"])
        );
        commit(&first.path, "shared.txt", "first\n");
        commit(&second.path, "shared.txt", "second\n");
        assert_eq!(
            fs::read_to_string(project.dir().join("shared.txt")).unwrap(),
            "base\n"
        );

        let merged = merge_execute(&project.sandbox(), &project.request("first")).expect("merge");
        assert_eq!(merged.kind, MergeKind::FastForward);
        assert_eq!(
            fs::read_to_string(project.dir().join("shared.txt")).unwrap(),
            "first\n"
        );
        assert_eq!(git(project.dir(), &["status", "--porcelain"]), "");

        let before = project.state();
        let report = merge_preflight(&project.sandbox(), "main", "second").expect("preflight");
        assert_eq!(project.state(), before);
        assert_eq!(report.pending_commits, 1);
        assert_eq!(report.conflicts, ["shared.txt"]);
        assert!(!report.can_merge());
        assert_eq!(
            project.rejection(&project.request("second")),
            MergeRejection::Conflicts {
                files: vec!["shared.txt".into()]
            }
        );

        let again = merge_execute(&project.sandbox(), &project.request("first")).expect("again");
        assert_eq!(again.kind, MergeKind::AlreadyMerged);
        assert_eq!(again.commit, merged.commit);
    }

    #[test]
    fn unrelated_local_changes_survive_and_stay_out_of_the_merge_commit() {
        let project = Project::new();
        let session = project.worktree("session");
        commit(&session.path, "dir/新文件.txt", "new\n");
        commit(&session.path, "shared.txt", "session\n");
        let target = commit(project.dir(), "main-only.txt", "main\n");

        write(project.dir(), "staged.txt", "staged\n");
        write(project.dir(), "other.txt", "staged edit\n");
        git(project.dir(), &["add", "staged.txt", "other.txt"]);
        write(project.dir(), "main-only.txt", "unstaged edit\n");
        write(project.dir(), "untracked.txt", "untracked\n");
        let status = git(project.dir(), &["status", "--porcelain"]);

        // The project may be a subdirectory of its repository.
        fs::create_dir_all(project.dir().join("sub")).unwrap();
        let sub = WorkspaceSandbox::new(project.dir().join("sub")).unwrap();
        let mut request = project.request("session");
        request.message = Some("- 合入会话".into());
        let merged = merge_execute(&sub, &request).expect("merge");

        assert_eq!(merged.kind, MergeKind::MergeCommit);
        assert_eq!(git(project.dir(), &["rev-parse", "main"]), merged.commit);
        assert_eq!(
            git(project.dir(), &["log", "-1", "--format=%P|%s"]),
            format!("{target} {}|- 合入会话", request.expected_source)
        );
        assert_eq!(git(project.dir(), &["status", "--porcelain"]), status);
        assert_eq!(
            git(
                project.dir(),
                &[
                    "-c",
                    "core.quotePath=false",
                    "diff",
                    "--name-only",
                    &target,
                    "HEAD"
                ]
            ),
            "dir/新文件.txt\nshared.txt"
        );
        assert_eq!(
            fs::read_to_string(project.dir().join("dir/新文件.txt")).unwrap(),
            "new\n"
        );
        assert_eq!(
            fs::read_to_string(project.dir().join("main-only.txt")).unwrap(),
            "unstaged edit\n"
        );
        assert_eq!(git(project.dir(), &["show", ":other.txt"]), "staged edit");
    }

    #[test]
    fn local_changes_in_the_way_of_the_merge_block_it() {
        let project = Project::new();
        commit(project.dir(), ".gitignore", "*.env\n");
        commit(project.dir(), "old/tracked.txt", "tracked\n");
        let session = project.worktree("session");
        write(&session.path, "secret.env", "session\n");
        git(&session.path, &["add", "-f", "secret.env"]);
        commit(&session.path, "shared.txt", "session\n");
        commit(&session.path, "notes/a.txt", "session\n");
        git(&session.path, &["rm", "-r", "old"]);
        commit(&session.path, "old", "now a file\n");
        let request = project.request("session");

        // An ignored file, a file where a directory is needed, an edit, and a leftover in a
        // directory that becomes a file.
        write(project.dir(), "secret.env", "mine\n");
        write(project.dir(), "notes", "mine\n");
        write(project.dir(), "shared.txt", "mine\n");
        write(project.dir(), "old/mine.txt", "mine\n");
        write(project.dir(), "unrelated.txt", "mine\n");
        let files: Vec<String> = ["notes", "old/mine.txt", "secret.env", "shared.txt"]
            .map(str::to_owned)
            .to_vec();
        let report = merge_preflight(&project.sandbox(), "main", "session").expect("preflight");
        assert_eq!(report.blocking_files, files);
        assert!(report.conflicts.is_empty());
        assert_eq!(
            project.rejection(&request),
            MergeRejection::LocalChanges { files }
        );

        for path in ["secret.env", "notes", "old/mine.txt"] {
            fs::remove_file(project.dir().join(path)).unwrap();
        }
        git(project.dir(), &["checkout", "--", "shared.txt"]);
        merge_execute(&project.sandbox(), &request).expect("merge once out of the way");
        assert_eq!(
            fs::read_to_string(project.dir().join("old")).unwrap(),
            "now a file\n"
        );
        assert_eq!(
            git(project.dir(), &["status", "--porcelain"]),
            "?? unrelated.txt"
        );
    }

    #[test]
    fn merge_requires_the_confirmed_commits_and_the_base_branch() {
        let project = Project::new();
        let session = project.worktree("session");
        commit(&session.path, "a.txt", "a\n");
        let outdated_source = project.request("session");
        let source_commit = commit(&session.path, "b.txt", "b\n");
        assert_eq!(
            project.rejection(&outdated_source),
            MergeRejection::Stale {
                source_commit: source_commit.clone(),
                target_commit: outdated_source.expected_target.clone(),
            }
        );

        let outdated_target = project.request("session");
        let target_commit = commit(project.dir(), "c.txt", "c\n");
        assert_eq!(
            project.rejection(&outdated_target),
            MergeRejection::Stale {
                source_commit,
                target_commit,
            }
        );

        let request = project.request("session");
        git(project.dir(), &["checkout", "-b", "elsewhere"]);
        assert_eq!(
            project.rejection(&request),
            MergeRejection::TargetNotOnBase {
                expected: "main".into(),
                actual: Some("elsewhere".into()),
            }
        );
        git(project.dir(), &["checkout", "main"]);
        git(
            project.dir(),
            &["merge", "--no-commit", "--no-ff", "session"],
        );
        assert_eq!(
            project.rejection(&request),
            MergeRejection::OperationInProgress
        );
    }

    /// A required filter that fails stops git in the middle of the checkout, as an unavailable LFS
    /// object does.
    #[test]
    fn checkout_failing_part_way_is_undone() {
        let project = Project::new();
        commit(project.dir(), "gone.txt", "gone\n");
        commit(project.dir(), "z.bin", "old\n");
        let session = project.worktree("session");
        commit(&session.path, "a/new.txt", "new\n");
        commit(&session.path, "shared.txt", "session\n");
        commit(&session.path, "z.bin", "session\n");
        commit(&session.path, ".gitattributes", "z.bin filter=broken\n");
        git(&session.path, &["rm", "gone.txt"]);
        git(&session.path, &["commit", "-m", "rm"]);
        git(project.dir(), &["config", "filter.broken.smudge", "false"]);
        git(project.dir(), &["config", "filter.broken.required", "true"]);
        write(project.dir(), "other.txt", "staged edit\n");
        git(project.dir(), &["add", "other.txt"]);

        let request = project.request("session");
        let before = project.state();
        let error = merge_execute(&project.sandbox(), &request).expect_err("checkout fails");
        assert!(matches!(error, CodingError::GitFailed { .. }), "{error}");
        assert_eq!(project.state(), before);
        assert!(!project.dir().join("a").exists());
        assert_eq!(
            fs::read_to_string(project.dir().join("shared.txt")).unwrap(),
            "base\n"
        );

        for side in ["filter.broken.smudge", "filter.broken.clean"] {
            git(project.dir(), &["config", side, "cat"]);
        }
        merge_execute(&project.sandbox(), &request).expect("merge after the filter works");
        assert_eq!(
            git(project.dir(), &["status", "--porcelain"]),
            "M  other.txt"
        );
    }

    #[cfg(unix)]
    #[test]
    fn refused_ref_update_puts_files_and_index_back() {
        let project = Project::new();
        let session = project.worktree("session");
        commit(&session.path, "a/new.txt", "new\n");
        commit(&session.path, "shared.txt", "session\n");
        write(project.dir(), "other.txt", "staged edit\n");
        git(project.dir(), &["add", "other.txt"]);
        let hook = project.dir().join(".git/hooks/reference-transaction");
        install_script(&hook, "exit 1");

        let request = project.request("session");
        let before = project.state();
        let error = merge_execute(&project.sandbox(), &request).expect_err("hook refuses");
        assert!(matches!(error, CodingError::GitFailed { .. }), "{error}");
        assert_eq!(project.state(), before);
        assert!(!project.dir().join("a").exists());
    }

    #[test]
    fn unfinished_work_counts_edits_and_commits_missing_from_the_base() {
        let project = Project::new();
        let session = project.worktree("session");
        let sandbox = WorkspaceSandbox::new(&session.path).unwrap();
        let check = || worktree_unfinished(&sandbox, "session", "main").expect("unfinished");
        assert!(check().is_finished());

        commit(&session.path, "a.txt", "a\n");
        write(&session.path, "shared.txt", "edit\n");
        write(&session.path, "notes/new.txt", "new\n");
        // Commits stay visible even if the worktree has something else checked out.
        git(&session.path, &["checkout", "--detach"]);
        commit(&session.path, "b.txt", "b\n");
        let report = check();
        assert_eq!(report.uncommitted_files, ["shared.txt", "notes/"]);
        assert_eq!(report.unmerged_commits, Some(2));
        assert_eq!(report.commits_off_branch, 1);
        assert!(report.ignored_files.is_empty());
        write(&session.path, ".gitignore", "target/\n.env\n");
        write(&session.path, "target/out", "built\n");
        write(&session.path, ".env", "KEY=1\n");
        assert_eq!(check().ignored_files, [".env", "target/"]);
        git(&session.path, &["update-index", "--skip-worktree", "a.txt"]);
        git(
            &session.path,
            &["update-index", "--assume-unchanged", "other.txt", "b.txt"],
        );
        assert_eq!(check().ignored_files, [".env", "target/"]);
        write(&session.path, "a.txt", "overlooked\n");
        write(&session.path, "other.txt", "overlooked\n");
        assert_eq!(
            check().ignored_files,
            [".env", "target/", "a.txt", "other.txt"]
        );
        git(
            &session.path,
            &["update-index", "--no-skip-worktree", "a.txt"],
        );
        git(&session.path, &["checkout", "--", "a.txt"]);

        git(&session.path, &["checkout", "--detach", "main"]);
        assert_eq!(check().unmerged_commits, Some(1));
        git(project.dir(), &["branch", "-m", "main", "renamed"]);
        assert_eq!(check().unmerged_commits, None);
        assert!(!check().is_finished());
    }

    #[test]
    fn a_worktree_started_from_another_session_builds_on_its_commits() {
        let project = Project::new();
        let first = project.worktree("first");
        let tip = commit(&first.path, "a.txt", "a\n");
        let moved = commit(project.dir(), "later.txt", "later\n");
        let start = |branch, from| {
            create_session_worktree(
                &project.sandbox(),
                &project.home.path().join("wt"),
                branch,
                Some(from),
            )
            .unwrap()
        };
        let second = start("second", "first");
        assert_eq!(git(&second.path, &["rev-parse", "HEAD"]).trim(), tip);
        assert_eq!(second.base_commit, first.base_commit);
        assert_eq!(second.base_branch, "main");
        assert!(matches!(
            create_session_worktree(
                &project.sandbox(),
                &project.home.path().join("wt"),
                "third",
                Some("gone")
            ),
            Err(CodingError::WorktreeUnavailable(WorktreeUnavailable::StartMissing { start, base }))
                if start == "gone" && base == "main"
        ));
        let third = start("third", "main");
        assert_eq!(third.base_commit, moved);

        // The directory of a lost worktree stays taken although its branch has another name now.
        git(&third.path, &["branch", "-m", "renamed"]);
        std::fs::remove_dir_all(&third.path).unwrap();
        let again = start("third", "renamed");
        assert_ne!(again.path, third.path);
    }

    #[test]
    fn worktrees_of_the_user_stay_registered_when_a_session_worktree_goes() {
        let project = Project::new();
        let own = project.home.path().join("own");
        git(
            project.dir(),
            &["worktree", "add", "-b", "own", own.to_str().unwrap()],
        );
        let away = project.home.path().join("unplugged");
        std::fs::rename(&own, &away).unwrap();
        let session = project.worktree("session");
        let root = project.home.path().join("wt");
        git_worktree_remove_under(&project.sandbox(), &root, &session.path, false).unwrap();
        // One whose directory someone else deleted can still be cleared away.
        let gone = project.worktree("gone");
        std::fs::remove_dir_all(&gone.path).unwrap();
        git_worktree_remove_under(&project.sandbox(), &root, &gone.path, false).unwrap();

        std::fs::rename(&away, &own).unwrap();
        assert_eq!(git(&own, &["branch", "--show-current"]).trim(), "own");
        let listed = git(project.dir(), &["worktree", "list"]);
        assert_eq!(listed.lines().count(), 2, "{listed}");
    }

    #[test]
    fn commits_of_the_base_that_a_push_would_carry_are_counted() {
        let project = Project::new();
        let remote = tempdir().unwrap();
        git(remote.path(), &["init", "--bare"]);
        git(
            project.dir(),
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        git(project.dir(), &["push", "origin", "main"]);
        commit(project.dir(), "private.txt", "not pushed\n");
        let session = project.worktree("session");
        commit(&session.path, "a.txt", "a\n");
        commit(project.dir(), "later.txt", "not part of the session\n");
        let carried =
            || unpublished_base_commits(&project.sandbox(), "session", "main", "origin").unwrap();
        assert_eq!(carried(), 1);
        git(project.dir(), &["push", "origin", "main"]);
        assert_eq!(carried(), 0);
    }

    #[test]
    fn a_repository_inside_the_worktree_is_named_before_it_goes() {
        let project = Project::new();
        let module = tempdir().unwrap();
        git(module.path(), &["init", "-b", "main"]);
        git(module.path(), &["config", "user.name", "Lilia Test"]);
        git(
            module.path(),
            &["config", "user.email", "lilia@example.com"],
        );
        commit(module.path(), "lib.txt", "lib\n");
        let allow = "protocol.file.allow=always";
        let url = module.path().to_str().unwrap();
        git(
            project.dir(),
            &["-c", allow, "submodule", "add", url, "lib"],
        );
        git(project.dir(), &["commit", "-m", "lib"]);
        let session = project.worktree("session");
        let sandbox = WorkspaceSandbox::new(&session.path).unwrap();
        let check = || worktree_unfinished(&sandbox, "session", "main").unwrap();
        assert!(check().ignored_files.is_empty());
        git(
            &session.path,
            &["-c", allow, "submodule", "update", "--init"],
        );
        assert_eq!(check().ignored_files, ["lib/"]);
    }

    #[test]
    fn branch_names_are_readable_valid_and_unique() {
        let project = Project::new();
        let sandbox = project.sandbox();
        let suggest = |title: &str| suggest_branch_name(&sandbox, title).expect("name");
        assert_eq!(suggest("Fix: Login  (v1.2)!"), "fix-login-v1-2");
        assert_eq!(suggest("修复登录页，闪烁。"), "修复登录页-闪烁");
        assert_eq!(suggest("🎉 ..."), "session");
        assert_eq!(suggest("CON"), "session-con");
        assert_eq!(suggest("Main"), "main-2");

        for title in ["修复登录页，闪烁。", "--force", "a.lock", &"长".repeat(300)] {
            let name = suggest(title);
            assert_eq!(project.worktree(&name).branch, name);
            assert_eq!(suggest(title), format!("{name}-2"));
        }
        git(project.dir(), &["branch", "topic/part"]);
        assert_eq!(suggest("topic"), "topic-2");
    }

    #[test]
    fn worktree_creation_reports_why_it_is_unavailable() {
        fn reason<T: std::fmt::Debug>(result: Result<T, CodingError>) -> WorktreeUnavailable {
            match result.expect_err("unavailable") {
                CodingError::WorktreeUnavailable(reason) => reason,
                other => panic!("unexpected error: {other}"),
            }
        }
        let empty = tempdir().unwrap();
        let sandbox = WorkspaceSandbox::new(empty.path()).unwrap();
        assert_eq!(
            reason(session_worktree_base(&sandbox)),
            WorktreeUnavailable::NotRepository
        );
        git(empty.path(), &["init"]);
        assert_eq!(
            reason(session_worktree_base(&sandbox)),
            WorktreeUnavailable::NoCommits
        );

        let project = Project::new();
        let created = project.worktree("feat/one");
        let worktrees = project.home.path().join("wt");
        assert_eq!(
            reason(create_session_worktree(
                &project.sandbox(),
                &worktrees,
                "feat/one",
                None
            )),
            WorktreeUnavailable::BranchExists {
                branch: "feat/one".into()
            }
        );
        assert!(created.path.join("shared.txt").is_file());
        assert_eq!(
            reason(create_session_worktree(
                &project.sandbox(),
                &worktrees,
                "feat/Aux",
                None
            )),
            WorktreeUnavailable::BranchNameReserved {
                branch: "feat/Aux".into()
            }
        );
        git(project.dir(), &["checkout", "--detach"]);
        assert_eq!(
            reason(create_session_worktree(
                &project.sandbox(),
                &worktrees,
                "two",
                None
            )),
            WorktreeUnavailable::DetachedHead
        );
    }

    #[test]
    fn failed_worktree_creation_leaves_no_branch_or_directory() {
        let project = Project::new();
        commit(project.dir(), ".gitattributes", "*.bin filter=broken\n");
        commit(project.dir(), "z.bin", "data\n");
        git(project.dir(), &["config", "filter.broken.smudge", "false"]);
        git(project.dir(), &["config", "filter.broken.required", "true"]);
        let worktrees = project.home.path().join("wt");
        create_session_worktree(&project.sandbox(), &worktrees, "session", None)
            .expect_err("checkout fails");
        assert_eq!(git(project.dir(), &["branch", "--list", "session"]), "");
        assert_eq!(fs::read_dir(&worktrees).unwrap().count(), 0);
        assert_eq!(git(project.dir(), &["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn hosted_remotes_are_recognised() {
        let parse =
            |raw| parse_hosted_remote(raw).map(|r| format!("{}/{}/{}", r.host, r.owner, r.name));
        for raw in [
            "https://github.com/acme/app.git",
            "https://user:token@GitHub.com/acme/app",
            "git@github.com:acme/app.git",
            "ssh://git@ssh.github.com:443/acme/app.git",
        ] {
            assert_eq!(parse(raw).as_deref(), Some("github.com/acme/app"), "{raw}");
        }
        for raw in [
            "C:/work/app",
            "/srv/git/app.git",
            "../a:b/app",
            "file:///srv/app/x",
        ] {
            assert_eq!(parse(raw), None, "{raw}");
        }
    }

    #[test]
    fn git_versions_without_merge_tree_are_recognised() {
        assert!(!supports_merge_tree("git version 2.37.7"));
        assert!(supports_merge_tree("git version 2.38.0.windows.1"));
        assert!(supports_merge_tree("git version 2.39.5 (Apple Git-154)"));
    }

    /// Written by a child process: a descriptor open for writing here could leak into a process
    /// forked by another test and make running the script fail with ETXTBSY.
    #[cfg(unix)]
    fn install_script(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let status = Command::new("sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod +x "$1""#,
                "sh",
            ])
            .arg(path)
            .arg(body)
            .status()
            .expect("install script");
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn pull_request_goes_through_gh_with_text_passed_verbatim() {
        let project = Project::new();
        git(project.dir(), &["branch", "session"]);
        let gh_path = project.home.path().join("bin/gh");
        install_script(
            &gh_path,
            r#"dir=$(dirname "$0")
if [ "$1" = auth ]; then
  [ "$4" = github.com ] && echo secret && exit 0
  echo "no oauth token found" >&2; exit 1
fi
if [ "$2" = list ]; then
  [ -f "$dir/open" ] && cat "$dir/open"
  exit 0
fi
for arg in "$@"; do printf '%s\n' "$arg"; done > "$dir/args"
cat > "$dir/body"
echo "Warning: something"
echo "https://github.com/acme/app/pull/7""#,
        );
        let gh = GhCli::with_program(&gh_path);
        let sandbox = project.sandbox();
        assert_eq!(
            gh.support(&sandbox, "origin").unwrap(),
            PullRequestSupport::UnsupportedRemote
        );
        git(
            project.dir(),
            &["remote", "add", "origin", "git@github.com:acme/app.git"],
        );
        git(
            project.dir(),
            &["remote", "add", "lab", "https://gitlab.example/acme/app"],
        );
        assert_eq!(
            gh.support(&sandbox, "origin").unwrap(),
            PullRequestSupport::Available {
                host: "github.com".into()
            }
        );
        assert_eq!(
            gh.support(&sandbox, "lab").unwrap(),
            PullRequestSupport::NotSignedIn {
                host: "gitlab.example".into()
            }
        );
        assert_eq!(
            GhCli::with_program(project.home.path().join("missing"))
                .support(&sandbox, "origin")
                .unwrap(),
            PullRequestSupport::NotInstalled
        );

        let draft = PullRequestDraft {
            remote: "origin".into(),
            title: "--web $(touch pwned) `id`".into(),
            body: "-- \"引用\"\n$HOME\n".into(),
            base: "main".into(),
            head: "session".into(),
        };
        assert_eq!(
            gh.create_pull_request(&sandbox, &draft).unwrap(),
            PullRequest {
                url: "https://github.com/acme/app/pull/7".into(),
                created: true
            }
        );
        assert_eq!(
            fs::read_to_string(project.home.path().join("bin/args")).unwrap(),
            "pr\ncreate\n--repo=github.com/acme/app\n--base=main\n--head=session\n\
             --title=--web $(touch pwned) `id`\n--body-file=-\n"
        );
        assert_eq!(
            fs::read_to_string(project.home.path().join("bin/body")).unwrap(),
            draft.body
        );
        assert!(!project.dir().join("pwned").exists());

        // Pushing again to a branch that has a pull request updates that one.
        fs::write(
            project.home.path().join("bin/open"),
            "https://github.com/acme/app/pull/3\n",
        )
        .unwrap();
        assert_eq!(
            gh.create_pull_request(&sandbox, &draft).unwrap(),
            PullRequest {
                url: "https://github.com/acme/app/pull/3".into(),
                created: false
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn hanging_gh_is_stopped() {
        let project = Project::new();
        let gh = project.home.path().join("gh");
        install_script(&gh, "sleep 30");
        let started = Instant::now();
        let error = run_gh(
            &gh,
            &project.sandbox(),
            &[],
            None,
            "gh",
            Duration::from_millis(200),
        )
        .expect_err("times out");
        assert!(matches!(error, CodingError::GhFailed { code: None, .. }));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
