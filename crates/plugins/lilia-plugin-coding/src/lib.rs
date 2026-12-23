pub mod diff;
pub mod git;
pub mod index;
pub mod integration;
pub mod lsp;
pub mod tools;

use std::path::PathBuf;
use std::sync::Arc;

use lilia_plugin_workspace::{
    DEFAULT_MAX_READ_BYTES, StaticWorkspaceResolver, WorkspaceError, WorkspaceResolver,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use diff::{
    DiffFile, DiffHunk, DiffLine, ShownHunk, extract_single_hunk_patch_from_raw,
    parse_unified_diff, render_single_hunk_patch,
};
pub use git::{
    DEFAULT_GIT_NETWORK_TIMEOUT_MS, DEFAULT_GIT_TIMEOUT_MS, DEFAULT_MAX_DIFF_BYTES,
    DEFAULT_MAX_GIT_OUTPUT_BYTES, GitBranchDetail, GitBranchInfo, GitCommitResult, GitConflictSide,
    GitDetailedStatusSnapshot, GitDiffResult, GitLogEntry, GitRemoteBranchInfo, GitStashEntry,
    GitStatusEntry, GitStatusSnapshot, GitTransferResult, GitWorktreeCreated, UncommittedPaths, WorktreeInfo,
    git_branch_delete, git_checkout_branch, git_commit, git_commit_paths, git_commit_with_options,
    git_diff, git_diff_bounded, git_diff_since, git_diff_staged, git_diff_unstaged, git_discard_file, git_fetch,
    git_ignored_paths, git_list_branch_details, git_list_branches, git_list_remote_branches,
    git_log, git_merge_abort, git_pull, git_push, git_rebase_continue, git_resolve_conflict,
    git_revert_hunk, git_show_commit, git_stage_all, git_stage_file, git_stage_hunk,
    git_stash_apply, git_stash_drop, git_stash_list, git_stash_pop, git_stash_push, git_stash_show,
    git_status, git_status_detailed, git_default_remote, git_uncommitted_paths, git_unstage_all, git_unstage_file, git_unstage_hunk,
    git_worktree_add, git_worktree_add_under, git_worktree_list, git_worktree_remove,
    git_worktree_remove_under, parse_git_status_porcelain_v2_z,
    parse_git_status_porcelain_z_detailed,
};
pub use index::{
    CodeIndexResult, DEFAULT_MAX_INDEX_FILE_BYTES, DEFAULT_MAX_INDEX_RESULTS, IndexCacheStats,
    SymbolEntry, SymbolIndexCache, SymbolKind, extract_file_outline, global_index_cache_stats,
    index_symbols, index_symbols_bounded, index_symbols_with_cache,
};
pub use integration::{
    GhCli, MergeKind, MergeOutcome, MergePreflight, MergeRejection, MergeRequest, PullRequest, PullRequestDraft,
    PullRequestSupport, SessionWorktree, SessionWorktreeBase, WorktreeUnavailable,
    WorktreeUnfinished, branch_unfinished, create_session_worktree, merge_execute, merge_preflight,
    session_worktree_base, suggest_branch_name, unpublished_base_commits, worktree_unfinished,
};
pub use lsp::{
    DEFAULT_LSP_TIMEOUT_MS, DiagnosticsCallback, LSP_CONFIG_FILE_NAME, LspClient,
    LspCompletionItem, LspConfigStore, LspDiagnostic, LspFileDiagnostics, LspHoverResult,
    LspLocation, LspManager, LspPosition, LspRange, LspServerConfig, default_lsp_server_configs,
    file_uri_to_path, path_to_file_uri, read_lsp_message, write_lsp_message,
};
pub use tools::{
    CODING_TOOL_PROTOCOL, CONTEXT_PLUGIN_ID, CONTEXT_PROVIDER_ID, CodingContextRunner,
    CodingToolProtocol, CodingToolRunner, MAX_PATCH_FILE_BYTES, PLUGIN_ID, PatchApplyResult,
    PatchEdit, TOOLS_RUNNER_ID, apply_patch_edits, collect_context_items, context_plugin,
    execute_tool_request, tool_descriptors, tools_plugin,
};

/// Structured errors produced by coding, git, diff, indexing, LSP, and patch operations.
#[derive(Debug, Error)]
pub enum CodingError {
    #[error("该改动已发生变化，请核对后重试")]
    HunkChanged,
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error("git executable failed to start: {0}")]
    GitSpawn(#[source] std::io::Error),
    #[error("git command `{command}` failed (exit {code:?}): {stderr}")]
    GitFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
    #[error("git output exceeded {limit} bytes")]
    OutputTooLarge { limit: usize },
    #[error("invalid patch for `{path}`: {reason}")]
    InvalidPatch { path: String, reason: String },
    #[error(transparent)]
    WorktreeUnavailable(#[from] WorktreeUnavailable),
    #[error(transparent)]
    MergeRejected(#[from] MergeRejection),
    /// A merge failed part-way and the listed files could not be put back.
    #[error("合入中断，部分文件未能恢复：{}（{reason}）", files.join("、"))]
    MergeRollbackIncomplete { files: Vec<String>, reason: String },
    /// `code` is `None` when `gh` was stopped by the timeout; the request may have reached GitHub.
    #[error("gh command `{command}` failed (exit {code:?}): {stderr}")]
    GhFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
    #[error("LSP error: {0}")]
    Lsp(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("coding I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl CodingError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Workspace(err) => err.code(),
            Self::GitSpawn(_) => "coding.git_unavailable",
            Self::GitFailed { .. } => "coding.git_failed",
            Self::OutputTooLarge { .. } => "coding.output_too_large",
            Self::InvalidPatch { .. } | Self::HunkChanged => "coding.invalid_patch",
            Self::WorktreeUnavailable(reason) => reason.code(),
            Self::MergeRejected(reason) => reason.code(),
            Self::MergeRollbackIncomplete { .. } => "coding.merge_rollback_incomplete",
            Self::GhFailed { .. } => "coding.gh_failed",
            Self::Lsp(_) => "coding.lsp_error",
            Self::InvalidInput(_) => "agent.invalid_input",
            Self::Io(_) => "coding.io",
        }
    }
}

fn default_lsp_manager() -> Arc<LspManager> {
    Arc::new(LspManager::with_defaults())
}

/// Configuration for LiliaCode coding tools and git context provider plugins.
#[derive(Clone, Serialize, Deserialize)]
pub struct CodingPluginConfig {
    pub workspace_root: PathBuf,
    pub max_read_bytes: usize,
    pub max_diff_bytes: usize,
    pub max_index_results: usize,
    pub max_index_file_bytes: usize,
    #[serde(skip)]
    resolver: Option<Arc<dyn WorkspaceResolver>>,
    #[serde(skip, default = "default_lsp_manager")]
    lsp_manager: Arc<LspManager>,
}

impl std::fmt::Debug for CodingPluginConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodingPluginConfig")
            .field("workspace_root", &self.workspace_root)
            .field("max_read_bytes", &self.max_read_bytes)
            .field("max_diff_bytes", &self.max_diff_bytes)
            .field("max_index_results", &self.max_index_results)
            .field("max_index_file_bytes", &self.max_index_file_bytes)
            .field("has_custom_resolver", &self.resolver.is_some())
            .finish()
    }
}

impl PartialEq for CodingPluginConfig {
    fn eq(&self, other: &Self) -> bool {
        self.workspace_root == other.workspace_root
            && self.max_read_bytes == other.max_read_bytes
            && self.max_diff_bytes == other.max_diff_bytes
            && self.max_index_results == other.max_index_results
            && self.max_index_file_bytes == other.max_index_file_bytes
    }
}

impl Eq for CodingPluginConfig {}

impl CodingPluginConfig {
    /// Creates a configuration bound to `workspace_root` with conservative default limits.
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            max_read_bytes: DEFAULT_MAX_READ_BYTES,
            max_diff_bytes: DEFAULT_MAX_DIFF_BYTES,
            max_index_results: DEFAULT_MAX_INDEX_RESULTS,
            max_index_file_bytes: DEFAULT_MAX_INDEX_FILE_BYTES,
            resolver: None,
            lsp_manager: default_lsp_manager(),
        }
    }

    pub fn with_resolver(mut self, resolver: Arc<dyn WorkspaceResolver>) -> Self {
        self.resolver = Some(resolver);
        self
    }

    pub fn with_lsp_manager(mut self, lsp_manager: Arc<LspManager>) -> Self {
        self.lsp_manager = lsp_manager;
        self
    }

    pub fn lsp_manager(&self) -> Arc<LspManager> {
        Arc::clone(&self.lsp_manager)
    }

    pub fn resolver(&self) -> Arc<dyn WorkspaceResolver> {
        self.resolver.clone().unwrap_or_else(|| {
            Arc::new(StaticWorkspaceResolver::new(
                &self.workspace_root,
                self.max_read_bytes,
            ))
        })
    }

    pub fn with_max_read_bytes(mut self, max_read_bytes: usize) -> Self {
        self.max_read_bytes = max_read_bytes;
        self
    }

    pub fn with_max_diff_bytes(mut self, max_diff_bytes: usize) -> Self {
        self.max_diff_bytes = max_diff_bytes;
        self
    }

    pub fn with_max_index_results(mut self, max_index_results: usize) -> Self {
        self.max_index_results = max_index_results;
        self
    }

    pub fn with_max_index_file_bytes(mut self, max_index_file_bytes: usize) -> Self {
        self.max_index_file_bytes = max_index_file_bytes;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use lilia_plugin_workspace::{WorkspaceError, WorkspaceSandbox};
    use mutsuki_agent_contracts::{
        AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentPermissionMode, AgentToolApproval,
        AgentToolExecuteRequest, CONTEXT_SOURCE_PROVIDER, ContextItemRef, ContextProviderRequest,
        ContextProviderResult, PermissionDecision, PermissionDecisionKind, PermissionRequest,
        ToolSideEffect, ToolTargetPayloadMode,
    };
    use mutsuki_runtime_contracts::{
        BatchEntry, BatchPayload, DispatchLane, OrderingRequirement, RunnerContext, RunnerResult,
        Task, WorkBatch, WorkResourcePlan,
    };
    use serde_json::{Value, json};
    use tempfile::tempdir;

    use super::*;

    fn work_batch(runner_id: &str, task: Task) -> WorkBatch {
        WorkBatch {
            batch_id: format!("batch-{}", task.task_id).into(),
            tick_id: "tick-1".into(),
            batch_key: runner_id.into(),
            entries: vec![BatchEntry {
                entry_id: task.task_id.as_str().into(),
                task_id: task.task_id.clone(),
                trace_id: None,
                parent_id: None,
                payload_index: 0,
                resource_requirement_indices: Vec::new(),
                cancel_index: Some(0),
                deadline_tick: None,
                priority: 0,
                lane: DispatchLane::Normal,
                ordering: OrderingRequirement::None,
            }],
            payload: BatchPayload::from_local_tasks(vec![task]),
            resource_plan: WorkResourcePlan::empty(),
            task_leases: Vec::new(),
        }
    }

    fn runner_ctx() -> RunnerContext {
        RunnerContext::new(
            1,
            1,
            "executor-1",
            None::<mutsuki_runtime_contracts::TaskLeaseId>,
            "invoke-1",
        )
    }

    fn run_single_task(
        runner: &mut Box<dyn mutsuki_runtime_sdk::Runner>,
        task: Task,
    ) -> mutsuki_runtime_sdk::RuntimeResult<RunnerResult> {
        let runner_id = runner.descriptor().runner_id.to_string();
        let batch = work_batch(&runner_id, task);
        let completion = runner
            .run_batch(runner_ctx(), batch)
            .expect("run_batch succeeds");
        let entry = completion
            .results
            .into_iter()
            .next()
            .expect("single task completion");
        match (entry.result, entry.error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(mutsuki_runtime_sdk::RuntimeFailure::new(error)),
            other => panic!("unexpected completion state: {other:?}"),
        }
    }

    fn approval_for_patch(
        session_id: &str,
        turn_id: &str,
        call_id: &str,
        version: u64,
        decision: PermissionDecisionKind,
    ) -> AgentToolApproval {
        AgentToolApproval {
            request: PermissionRequest {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: call_id.to_owned(),
                tool: "coding.apply_patch".to_owned(),
                side_effect: ToolSideEffect::WorkspaceWrite,
                summary: "Apply patch".to_owned(),
                version,
            },
            decision: PermissionDecision {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: call_id.to_owned(),
                version,
                decision,
            },
        }
    }

    fn run_git(repo: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_temp_git_repo(root: &Path) {
        run_git(root, &["init"]);
        run_git(root, &["config", "user.name", "Lilia Test"]);
        run_git(root, &["config", "user.email", "lilia@example.com"]);
        fs::create_dir_all(root.join("src")).expect("create src");
        fs::write(
            root.join("src/lib.rs"),
            "pub struct Greeter;\n\npub fn greet() -> &'static str {\n    \"hello\"\n}\n",
        )
        .expect("write lib.rs");
        fs::write(root.join("README.md"), "# Demo Repo\n").expect("write README.md");
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "initial commit"]);
    }

    #[test]
    fn parse_unified_diff_handles_hunks_new_files_and_triple_dashes_in_content() {
        let raw = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn demo() {
--- removed double dash comment
+++ added double plus comment
 }
diff --git a/new.txt b/new.txt
new file mode 100644
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,2 @@
+line one
+line two
";

        let files = parse_unified_diff(raw);
        assert_eq!(files.len(), 2);

        assert_eq!(files[0].old_path.as_deref(), Some("src/lib.rs"));
        assert_eq!(files[0].new_path.as_deref(), Some("src/lib.rs"));
        assert_eq!(files[0].path, "src/lib.rs");
        assert_eq!(files[0].hunks.len(), 1);
        assert_eq!(files[0].hunks[0].old_start, 1);
        assert_eq!(files[0].hunks[0].old_lines, 3);
        assert_eq!(files[0].hunks[0].new_start, 1);
        assert_eq!(files[0].hunks[0].new_lines, 3);
        assert_eq!(
            files[0].hunks[0].lines,
            vec![
                DiffLine::Context("fn demo() {".into()),
                DiffLine::Removed("-- removed double dash comment".into()),
                DiffLine::Added("++ added double plus comment".into()),
                DiffLine::Context("}".into()),
            ]
        );

        assert_eq!(files[1].old_path, None);
        assert_eq!(files[1].new_path.as_deref(), Some("new.txt"));
        assert_eq!(files[1].path, "new.txt");
        assert_eq!(files[1].hunks[0].lines.len(), 2);
        assert_eq!(
            files[1].hunks[0].lines[0],
            DiffLine::Added("line one".into())
        );
    }

    #[test]
    fn git_status_diff_and_worktree_list_inspect_real_temp_repo() {
        let non_git = tempdir().expect("non-git tempdir");
        let non_git_sandbox = WorkspaceSandbox::new(non_git.path()).expect("sandbox");
        let non_git_status = git_status(&non_git_sandbox).expect("non-git status");
        assert!(!non_git_status.is_git_repo);
        assert!(non_git_status.branch.is_none());
        let non_git_diff = git_diff(&non_git_sandbox).expect("non-git diff");
        assert!(!non_git_diff.is_git_repo);
        assert!(non_git_diff.files.is_empty());

        let repo = tempdir().expect("git tempdir");
        init_temp_git_repo(repo.path());
        let sandbox = WorkspaceSandbox::new(repo.path()).expect("sandbox");

        // Stage a change, leave an unstaged change, and add an untracked file.
        fs::write(repo.path().join("README.md"), "# Demo Repo\nupdated\n").expect("edit README");
        run_git(repo.path(), &["add", "README.md"]);
        fs::write(
            repo.path().join("src/lib.rs"),
            "pub struct Greeter;\n\npub fn greet() -> &'static str {\n    \"hi\"\n}\n",
        )
        .expect("edit lib.rs");
        fs::write(repo.path().join("notes.txt"), "untracked\n").expect("write untracked");

        let status = git_status(&sandbox).expect("git status");
        assert!(status.is_git_repo);
        assert!(status.branch.is_some());
        assert_eq!(status.staged, vec!["README.md"]);
        assert_eq!(status.unstaged, vec!["src/lib.rs"]);
        assert_eq!(status.untracked, vec!["notes.txt"]);

        let diff = git_diff(&sandbox).expect("git diff");
        assert!(diff.is_git_repo);
        assert!(!diff.truncated);
        assert!(diff.files.iter().any(|f| f.path == "README.md"));
        assert!(diff.files.iter().any(|f| f.path == "src/lib.rs"));
        assert!(diff.raw_diff.contains("+\"hi\"") || diff.raw_diff.contains("+    \"hi\""));

        let worktrees = git_worktree_list(&sandbox).expect("worktrees");
        assert_eq!(worktrees.len(), 1);
        assert!(worktrees[0].head.is_some());
        assert!(worktrees[0].branch.is_some());
    }

    #[test]
    fn git_worktree_add_isolates_edits_and_removes_cleanly() {
        let repo = tempdir().expect("git tempdir");
        init_temp_git_repo(repo.path());
        let sandbox = WorkspaceSandbox::new(repo.path()).expect("sandbox");
        let original_lib = fs::read_to_string(repo.path().join("src/lib.rs")).expect("read main");

        let wt_parent = tempdir().expect("worktree parent tempdir");

        // Arbitrary out-of-root escape without approved worktree root is rejected.
        let escape_err =
            git_worktree_add(&sandbox, &wt_parent.path().join("arbitrary-escape"), None)
                .unwrap_err();
        assert!(matches!(
            escape_err,
            CodingError::Workspace(WorkspaceError::PathEscape { .. })
        ));
        let rel_escape = git_worktree_add(&sandbox, Path::new("../outside-wt"), None).unwrap_err();
        assert!(matches!(
            rel_escape,
            CodingError::Workspace(WorkspaceError::PathEscape { .. })
        ));

        // 1. Detached HEAD worktree under explicit approved root
        let detached_dir = wt_parent.path().join("wt-detached");
        let created = git_worktree_add_under(&sandbox, wt_parent.path(), &detached_dir, None)
            .expect("add detached wt");
        assert_eq!(
            std::fs::canonicalize(&created.path).unwrap(),
            std::fs::canonicalize(&detached_dir).unwrap()
        );
        assert!(created.branch.is_none());
        assert!(!created.head_commit.is_empty());
        assert!(detached_dir.join("src/lib.rs").is_file());

        // Edit inside the detached worktree; main repo must remain completely untouched.
        fs::write(
            detached_dir.join("src/lib.rs"),
            "pub fn greet() -> &'static str { \"isolated\" }\n",
        )
        .expect("edit worktree file");
        fs::write(detached_dir.join("worktree-only.txt"), "temp\n").expect("add untracked");

        assert_eq!(
            fs::read_to_string(repo.path().join("src/lib.rs")).expect("read main again"),
            original_lib
        );
        assert!(!repo.path().join("worktree-only.txt").exists());
        let main_status = git_status(&sandbox).expect("main status");
        assert!(main_status.unstaged.is_empty());
        assert!(main_status.untracked.is_empty());

        let wt_sandbox = WorkspaceSandbox::new(&detached_dir).expect("wt sandbox");
        let wt_status = git_status(&wt_sandbox).expect("wt status");
        assert_eq!(wt_status.unstaged, vec!["src/lib.rs"]);
        assert_eq!(wt_status.untracked, vec!["worktree-only.txt"]);
        assert_eq!(git_worktree_list(&sandbox).expect("list 2").len(), 2);

        // Removing dirty worktree without force fails; force removes it cleanly.
        assert!(git_worktree_remove(&sandbox, &detached_dir, false).is_err());
        git_worktree_remove(&sandbox, &detached_dir, true).expect("force remove detached wt");
        assert!(!detached_dir.exists());
        assert_eq!(git_worktree_list(&sandbox).expect("list 1").len(), 1);

        // 2. Named-branch worktree under `worktrees/` dir (clean remove with force = false)
        let worktrees_dir = wt_parent.path().join("worktrees");
        fs::create_dir_all(&worktrees_dir).expect("create worktrees dir");
        let branch_dir = worktrees_dir.join("wt-branch");
        let created_branch = git_worktree_add(&sandbox, &branch_dir, Some("feat/subagent-iso"))
            .expect("add branch wt");
        assert_eq!(created_branch.branch.as_deref(), Some("feat/subagent-iso"));
        assert_eq!(created_branch.head_commit, created.head_commit);
        assert_eq!(git_worktree_list(&sandbox).expect("list 2b").len(), 2);

        git_worktree_remove(&sandbox, &branch_dir, false).expect("clean remove branch wt");
        assert!(!branch_dir.exists());
        assert_eq!(git_worktree_list(&sandbox).expect("list 1b").len(), 1);

        // Refuses removing the main workspace itself (absolute or relative `.`) and flag-like paths.
        let remove_main_err = git_worktree_remove(&sandbox, repo.path(), true).unwrap_err();
        assert!(matches!(remove_main_err, CodingError::InvalidInput(_)));
        let remove_dot_err = git_worktree_remove(&sandbox, Path::new("."), true).unwrap_err();
        assert!(matches!(remove_dot_err, CodingError::InvalidInput(_)));
        let remove_flag_err =
            git_worktree_remove(&sandbox, Path::new("--force"), true).unwrap_err();
        assert!(matches!(remove_flag_err, CodingError::InvalidInput(_)));
        let add_dot_err = git_worktree_add(&sandbox, Path::new("."), None).unwrap_err();
        assert!(matches!(add_dot_err, CodingError::InvalidInput(_)));
        let add_flag_err = git_worktree_add(&sandbox, Path::new("--force"), None).unwrap_err();
        assert!(matches!(add_flag_err, CodingError::InvalidInput(_)));

        // 3. Relative worktree path resolves against sandbox.root() (not process CWD) consistently.
        let rel_wt = Path::new(".lilia-rel-wt");
        let created_rel = git_worktree_add(&sandbox, rel_wt, None).expect("add relative wt");
        assert!(created_rel.path.is_absolute());
        assert!(created_rel.path.join("src/lib.rs").is_file());
        git_worktree_remove(&sandbox, rel_wt, false).expect("remove relative wt");
        assert!(!created_rel.path.exists());
    }

    #[test]
    fn index_symbols_extracts_rust_markdown_toml_with_filters_and_bounds() {
        let root = tempdir().expect("workspace tempdir");
        fs::create_dir_all(root.path().join("src")).expect("create src");
        fs::create_dir_all(root.path().join("docs")).expect("create docs");
        fs::create_dir_all(root.path().join("target")).expect("create target");

        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\n\n[[bin]]\nname = \"demo-bin\"\n",
        )
        .expect("write Cargo.toml");
        fs::write(
            root.path().join("src/lib.rs"),
            r#"pub struct Config {
    pub value: usize,
}

pub enum Mode {
    Fast,
}

pub trait Runner {
    fn step(&self);
}

impl Runner for Config {
    fn step(&self) {}
}

pub async fn start_engine() {}
"#,
        )
        .expect("write lib.rs");
        fs::write(
            root.path().join("docs/guide.md"),
            "# Architecture\n```bash\n# ignored comment\n```\n## Details\n",
        )
        .expect("write guide.md");
        fs::write(
            root.path().join("target/generated.rs"),
            "pub fn ignored_target_fn() {}\n",
        )
        .expect("write target file");

        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let all = index_symbols(&sandbox, None, None, 100).expect("index all");
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Section && s.name == "package")
        );
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Section && s.name == "bin")
        );
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Heading && s.name == "Architecture")
        );
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Heading && s.name == "Details")
        );
        assert!(!all.iter().any(|s| s.name == "ignored comment"));
        assert!(!all.iter().any(|s| s.name == "ignored_target_fn"));
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Struct && s.name == "Config")
        );
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Enum && s.name == "Mode")
        );
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Trait && s.name == "Runner")
        );
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Impl && s.name == "Runner for Config")
        );
        assert!(
            all.iter()
                .any(|s| s.kind == SymbolKind::Function && s.name == "start_engine")
        );

        let query_hits =
            index_symbols(&sandbox, Some("start_"), Some("src"), 10).expect("filtered");
        assert_eq!(query_hits.len(), 1);
        assert_eq!(query_hits[0].path, "src/lib.rs");
        assert_eq!(query_hits[0].name, "start_engine");

        let bounded = index_symbols_bounded(&sandbox, None, None, 2, 1024 * 1024).expect("bounded");
        assert_eq!(bounded.symbols.len(), 2);
        assert!(bounded.truncated);

        let escape = index_symbols(&sandbox, None, Some("../outside"), 10).unwrap_err();
        assert!(matches!(
            escape,
            CodingError::Workspace(WorkspaceError::PathEscape { .. })
        ));
    }

    #[test]
    fn tool_descriptors_declare_side_effects_and_approval_requirements() {
        let descriptors = tool_descriptors();
        assert_eq!(descriptors.len(), 9);
        let by_name: std::collections::BTreeMap<_, _> = descriptors
            .into_iter()
            .map(|tool| (tool.name.clone(), tool))
            .collect();

        for read_tool in [
            "coding.git_status",
            "coding.git_diff",
            "coding.git_worktree_list",
            "coding.code_index",
            "coding.lsp_diagnostics",
            "coding.lsp_definition",
            "coding.lsp_references",
            "coding.lsp_hover",
        ] {
            let tool = by_name.get(read_tool).expect("read tool registered");
            assert_eq!(tool.side_effect, ToolSideEffect::WorkspaceRead);
            assert!(!tool.requires_approval);
            assert_eq!(
                tool.target_payload_mode,
                ToolTargetPayloadMode::ExecutionRequest
            );
            assert_eq!(tool.target_protocol_id, CODING_TOOL_PROTOCOL);
        }

        let patch_tool = by_name
            .get("coding.apply_patch")
            .expect("patch tool registered");
        assert_eq!(patch_tool.side_effect, ToolSideEffect::WorkspaceWrite);
        assert!(patch_tool.requires_approval);
        assert_eq!(
            patch_tool.target_payload_mode,
            ToolTargetPayloadMode::ExecutionRequest
        );
        assert_eq!(patch_tool.target_protocol_id, CODING_TOOL_PROTOCOL);
    }

    #[test]
    fn tools_plugin_executes_git_index_and_enforces_apply_patch_approval() {
        let repo = tempdir().expect("git tempdir");
        init_temp_git_repo(repo.path());
        fs::write(
            repo.path().join("src/lib.rs"),
            "pub struct Greeter;\n\npub fn greet() -> &'static str {\n    \"hello\"\n}\n",
        )
        .expect("write lib.rs");

        let config = CodingPluginConfig::new(repo.path());
        let mut loaded = tools_plugin(config).build();
        assert_eq!(loaded.manifest.plugin_id.as_str(), PLUGIN_ID);
        let mut runner = loaded.runners.pop().expect("tools runner");

        // 1. coding.code_index
        let index_req = AgentToolExecuteRequest {
            call_id: Some("call-index".into()),
            name: "coding.code_index".into(),
            input: json!({ "query": "greet", "path_prefix": "src" }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let index_res = run_single_task(
            &mut runner,
            Task::new(
                "task-index",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(index_req).unwrap(),
            ),
        )
        .expect("index succeeds");
        let index_out = index_res.output.expect("index output");
        assert_eq!(index_out["symbols"][0]["name"], "Greeter");
        assert_eq!(index_out["symbols"][1]["name"], "greet");

        // 2. coding.apply_patch blocked without approval
        let unapproved = AgentToolExecuteRequest {
            call_id: Some("call-patch-1".into()),
            name: "coding.apply_patch".into(),
            input: json!({
                "path": "src/lib.rs",
                "edits": [{ "search": "\"hello\"", "replace": "\"patched\"" }]
            }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-patch-1",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(unapproved).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.approval_required");

        // 3. coding.apply_patch blocked when call_id mismatches approval action_id
        let mismatched = AgentToolExecuteRequest {
            call_id: Some("call-patch-actual".into()),
            name: "coding.apply_patch".into(),
            input: json!({
                "path": "src/lib.rs",
                "edits": [{ "search": "\"hello\"", "replace": "\"patched\"" }]
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_patch(
                "sess-1",
                "turn-1",
                "call-patch-other",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-patch-2",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(mismatched).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.approval.invalid_binding");

        // 4. coding.apply_patch fails atomically if any edit misses (original file preserved)
        let atomic_fail = AgentToolExecuteRequest {
            call_id: Some("call-patch-3".into()),
            name: "coding.apply_patch".into(),
            input: json!({
                "path": "src/lib.rs",
                "edits": [
                    { "search": "\"hello\"", "replace": "\"temp\"" },
                    { "search": "does_not_exist", "replace": "nope" }
                ]
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_patch(
                "sess-1",
                "turn-1",
                "call-patch-3",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-patch-3",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(atomic_fail).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "coding.invalid_patch");
        assert!(
            fs::read_to_string(repo.path().join("src/lib.rs"))
                .unwrap()
                .contains("\"hello\"")
        );

        // 5. coding.apply_patch succeeds atomically with valid bound approval
        let approved = AgentToolExecuteRequest {
            call_id: Some("call-patch-4".into()),
            name: "coding.apply_patch".into(),
            input: json!({
                "path": "src/lib.rs",
                "edits": [
                    { "search": "pub struct Greeter;", "replace": "pub struct CodingGreeter;" },
                    { "search": "\"hello\"", "replace": "\"patched\"" }
                ]
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_patch(
                "sess-1",
                "turn-1",
                "call-patch-4",
                2,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let patch_res = run_single_task(
            &mut runner,
            Task::new(
                "task-patch-4",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(approved).unwrap(),
            ),
        )
        .expect("approved patch succeeds");
        let patch_out = patch_res.output.expect("patch output");
        assert_eq!(patch_out["path"], "src/lib.rs");
        assert_eq!(patch_out["edits_applied"], 2);
        let updated = fs::read_to_string(repo.path().join("src/lib.rs")).unwrap();
        assert!(updated.contains("CodingGreeter"));
        assert!(updated.contains("\"patched\""));

        // 6. coding.git_status & coding.git_diff reflect the patched file
        let status_req = AgentToolExecuteRequest {
            call_id: Some("call-status".into()),
            name: "coding.git_status".into(),
            input: json!({}),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let status_res = run_single_task(
            &mut runner,
            Task::new(
                "task-status",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(status_req).unwrap(),
            ),
        )
        .expect("status succeeds");
        let status_out = status_res.output.expect("status output");
        assert_eq!(status_out["is_git_repo"], true);
        assert_eq!(status_out["unstaged"], json!(["src/lib.rs"]));

        let diff_req = AgentToolExecuteRequest {
            call_id: Some("call-diff".into()),
            name: "coding.git_diff".into(),
            input: json!({}),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let diff_res = run_single_task(
            &mut runner,
            Task::new(
                "task-diff",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(diff_req).unwrap(),
            ),
        )
        .expect("diff succeeds");
        let diff_out = diff_res.output.expect("diff output");
        assert_eq!(diff_out["files"][0]["path"], "src/lib.rs");
    }

    #[test]
    fn context_plugin_collects_git_status_and_omits_non_git_workspace() {
        let non_git = tempdir().expect("non-git tempdir");
        let non_git_sandbox = WorkspaceSandbox::new(non_git.path()).expect("sandbox");
        assert!(
            collect_context_items(&non_git_sandbox, "1")
                .expect("collect")
                .is_empty()
        );
        let mut non_git_runner = context_plugin(CodingPluginConfig::new(non_git.path()))
            .build()
            .runners
            .pop()
            .expect("non-git context runner");
        let non_git_req = ContextProviderRequest {
            session_id: "sess-0".into(),
            turn_id: "turn-0".into(),
            provider_id: CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let non_git_res = run_single_task(
            &mut non_git_runner,
            Task::new(
                "ctx-non-git",
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                serde_json::to_value(&non_git_req).unwrap(),
            ),
        )
        .expect("non-git context collect succeeds");
        let non_git_output: ContextProviderResult =
            serde_json::from_value(non_git_res.output.expect("non-git output")).unwrap();
        assert!(!non_git_output.summary.trim().is_empty());
        let non_git_items: Vec<ContextItemRef> =
            serde_json::from_value(non_git_res.events[0].payload["items"].clone()).unwrap();
        assert!(non_git_items.is_empty());

        let repo = tempdir().expect("git tempdir");
        init_temp_git_repo(repo.path());
        fs::write(repo.path().join("untracked.md"), "draft\n").expect("write untracked");

        let config = CodingPluginConfig::new(repo.path());
        let mut loaded = context_plugin(config).build();
        assert_eq!(loaded.manifest.plugin_id.as_str(), CONTEXT_PLUGIN_ID);
        let mut runner = loaded.runners.pop().expect("context runner");
        assert_eq!(runner.descriptor().runner_id.as_str(), CONTEXT_PROVIDER_ID);

        let request = ContextProviderRequest {
            session_id: "sess-1".into(),
            turn_id: "turn-1".into(),
            provider_id: CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let res = run_single_task(
            &mut runner,
            Task::new(
                "ctx-1",
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                serde_json::to_value(&request).unwrap(),
            ),
        )
        .expect("context collect succeeds");

        let result: ContextProviderResult =
            serde_json::from_value(res.output.expect("context output")).expect("decode result");
        assert_eq!(result.provider_id, CONTEXT_PROVIDER_ID);
        assert!(result.summary.contains("untracked: 1"));
        assert!(result.summary.contains("untracked.md"));

        let items: Vec<ContextItemRef> =
            serde_json::from_value(res.events[0].payload["items"].clone()).expect("decode items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item_id, "coding:git_status");
        assert_eq!(items[0].provenance.provider_id, CONTEXT_PROVIDER_ID);
        assert_eq!(items[0].provenance.source_kind, CONTEXT_SOURCE_PROVIDER);
        assert_eq!(items[0].provenance.source_id, "coding:git_status");
    }

    fn shown(diff: &GitDiffResult, index: usize) -> ShownHunk {
        let hunk = &diff.files[0].hunks[index];
        ShownHunk {
            header: hunk.header.clone(),
            lines: hunk
                .lines
                .iter()
                .map(|line| format!("{}{}", line.prefix(), line.as_str()))
                .collect(),
        }
    }

    #[test]
    fn identical_hunks_are_told_apart_by_position() {
        let repo = tempdir().expect("git tempdir");
        init_temp_git_repo(repo.path());
        let path = repo.path().join("src/same.txt");
        let mut lines = vec!["same"; 40];
        fs::write(&path, lines.join("\n") + "\n").expect("write");
        run_git(repo.path(), &["add", "src/same.txt"]);
        run_git(repo.path(), &["commit", "-m", "add same.txt"]);
        // Each edit adds a line, so that staging the first moves the second.
        lines[9] = "same\nadded";
        lines[29] = "same\nadded";
        fs::write(&path, lines.join("\n") + "\n").expect("edit");
        let sandbox = WorkspaceSandbox::new(repo.path()).expect("sandbox");
        let diff = git_diff_unstaged(&sandbox, DEFAULT_MAX_DIFF_BYTES).expect("diff");
        let (first, second) = (shown(&diff, 0), shown(&diff, 1));
        assert_eq!(first.lines, second.lines);

        git_stage_hunk(&sandbox, "src/same.txt", &first).expect("stage first");
        let again = git_revert_hunk(&sandbox, "src/same.txt", &first);
        assert!(matches!(again, Err(CodingError::HunkChanged)));
        git_revert_hunk(&sandbox, "src/same.txt", &second).expect("revert second");
        lines[29] = "same";
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            lines.join("\n") + "\n"
        );
    }

    #[test]
    fn git_hunk_and_file_review_operations_stage_unstage_revert_and_commit() {
        let repo = tempdir().expect("git tempdir");
        init_temp_git_repo(repo.path());

        let original_lines: Vec<String> =
            (1..=30).map(|i| format!("line_{i:02}_original")).collect();
        let original = format!("{}\n", original_lines.join("\n"));
        fs::write(repo.path().join("src/multi.txt"), &original).expect("write multi.txt");
        run_git(repo.path(), &["add", "src/multi.txt"]);
        run_git(repo.path(), &["commit", "-m", "add multi.txt"]);

        let sandbox = WorkspaceSandbox::new(repo.path()).expect("sandbox");

        // Modify line 2 (hunk 0) and line 29 (hunk 1) so git produces 2 distinct hunks.
        let mut modified_lines = original_lines.clone();
        modified_lines[1] = "line_02_edited_top".to_owned();
        modified_lines[28] = "line_29_edited_bottom".to_owned();
        let modified = format!("{}\n", modified_lines.join("\n"));
        fs::write(repo.path().join("src/multi.txt"), &modified).expect("edit multi.txt");

        let unstaged_before =
            git_diff_unstaged(&sandbox, DEFAULT_MAX_DIFF_BYTES).expect("unstaged");
        assert_eq!(unstaged_before.files.len(), 1);
        assert_eq!(unstaged_before.files[0].hunks.len(), 2);

        // 1. Stage ONLY hunk 0 (top change)
        let status = git_stage_hunk(&sandbox, "src/multi.txt", &shown(&unstaged_before, 0))
            .expect("stage hunk 0");
        assert!(status.staged.contains(&"src/multi.txt".to_owned()));
        assert!(status.unstaged.contains(&"src/multi.txt".to_owned()));

        let staged_after = git_diff_staged(&sandbox, DEFAULT_MAX_DIFF_BYTES).expect("staged");
        assert_eq!(staged_after.files.len(), 1);
        assert_eq!(staged_after.files[0].hunks.len(), 1);
        assert!(staged_after.raw_diff.contains("+line_02_edited_top"));
        assert!(!staged_after.raw_diff.contains("line_29_edited_bottom"));

        let unstaged_after = git_diff_unstaged(&sandbox, DEFAULT_MAX_DIFF_BYTES).expect("unstaged");
        assert_eq!(unstaged_after.files.len(), 1);
        assert_eq!(unstaged_after.files[0].hunks.len(), 1);
        assert!(unstaged_after.raw_diff.contains("+line_29_edited_bottom"));

        // 2. Unstage ONLY hunk 0 -> staged becomes empty, both hunks back in unstaged
        let status = git_unstage_hunk(&sandbox, "src/multi.txt", &shown(&staged_after, 0))
            .expect("unstage hunk 0");
        assert!(status.staged.is_empty());
        assert_eq!(status.unstaged, vec!["src/multi.txt"]);
        let unstaged_both = git_diff_unstaged(&sandbox, DEFAULT_MAX_DIFF_BYTES).expect("both");
        assert_eq!(unstaged_both.files[0].hunks.len(), 2);

        // 3. Revert ONLY hunk 1 (bottom change) -> top change remains, bottom restored
        git_revert_hunk(&sandbox, "src/multi.txt", &shown(&unstaged_both, 1))
            .expect("revert hunk 1");
        let after_revert = fs::read_to_string(repo.path().join("src/multi.txt")).unwrap();
        assert!(after_revert.contains("line_02_edited_top"));
        assert!(after_revert.contains("line_29_original"));
        assert!(!after_revert.contains("line_29_edited_bottom"));

        // 4. Stage file, unstage file, discard tracked & untracked files, then stage & commit
        let st = git_stage_file(&sandbox, "src/multi.txt").expect("stage file");
        assert_eq!(st.staged, vec!["src/multi.txt"]);
        assert!(st.unstaged.is_empty());

        let st = git_unstage_file(&sandbox, "src/multi.txt").expect("unstage file");
        assert!(st.staged.is_empty());
        assert_eq!(st.unstaged, vec!["src/multi.txt"]);

        fs::write(repo.path().join("scratch.tmp"), "temp\n").expect("write untracked");
        let st = git_discard_file(&sandbox, "scratch.tmp").expect("discard untracked");
        assert!(!repo.path().join("scratch.tmp").exists());
        assert!(st.untracked.is_empty());

        fs::write(repo.path().join("README.md"), "# Throwaway\n").expect("edit README");
        git_discard_file(&sandbox, "README.md").expect("discard tracked README");
        assert_eq!(
            fs::read_to_string(repo.path().join("README.md"))
                .unwrap()
                .replace("\r\n", "\n"),
            "# Demo Repo\n"
        );

        git_stage_file(&sandbox, "src/multi.txt").expect("stage multi for commit");
        let commit = git_commit(&sandbox, "feat: update line 2").expect("commit");
        assert_eq!(commit.commit_hash.len(), 40);
        let clean = git_status(&sandbox).expect("clean status");
        assert!(clean.staged.is_empty());
        assert!(clean.unstaged.is_empty());

        // Reject path escape on git review ops
        let escape = git_stage_file(&sandbox, "../outside.txt").unwrap_err();
        assert!(matches!(
            escape,
            CodingError::Workspace(WorkspaceError::PathEscape { .. })
        ));

        // 5. Bulk stage/unstage + branch list/checkout helpers
        fs::write(repo.path().join("bulk_a.txt"), "a\n").expect("write bulk_a");
        fs::write(repo.path().join("bulk_b.txt"), "b\n").expect("write bulk_b");
        let st = git_stage_all(&sandbox).expect("stage all");
        assert!(st.staged.contains(&"bulk_a.txt".to_owned()));
        assert!(st.staged.contains(&"bulk_b.txt".to_owned()));
        let st = git_unstage_all(&sandbox).expect("unstage all");
        assert!(st.staged.is_empty());
        assert!(st.untracked.contains(&"bulk_a.txt".to_owned()));
        assert!(st.untracked.contains(&"bulk_b.txt".to_owned()));
        git_discard_file(&sandbox, "bulk_a.txt").expect("clean a");
        git_discard_file(&sandbox, "bulk_b.txt").expect("clean b");

        let branches_before = git_list_branches(&sandbox).expect("list branches");
        assert_eq!(branches_before.len(), 1);
        assert!(branches_before[0].is_current);
        let original_branch = branches_before[0].name.clone();

        let st = git_checkout_branch(&sandbox, "feature/test-branch", true)
            .expect("checkout new branch");
        assert_eq!(st.branch.as_deref(), Some("feature/test-branch"));
        let branches_after = git_list_branches(&sandbox).expect("list branches after create");
        assert!(
            branches_after
                .iter()
                .any(|b| b.name == "feature/test-branch" && b.is_current)
        );
        let st = git_checkout_branch(&sandbox, &original_branch, false)
            .expect("checkout original branch");
        assert_eq!(st.branch.as_deref(), Some(original_branch.as_str()));
    }

    #[test]
    fn tree_sitter_code_index_extracts_symbols_across_rust_ts_tsx_js_python_go() {
        let root = tempdir().expect("multilang tempdir");
        fs::create_dir_all(root.path().join("src")).unwrap();

        fs::write(
            root.path().join("src/engine.rs"),
            "pub type EngineId = u64;\npub struct Engine;\npub enum State { Idle }\npub trait Runnable {\n    fn run(&self);\n}\nimpl Runnable for Engine {\n    fn run(&self) {}\n}\npub fn boot_engine() {}\n",
        )
        .unwrap();

        fs::write(
            root.path().join("src/client.ts"),
            "export interface ApiClient {\n  fetchData(id: string): Promise<void>;\n}\nexport enum Role { Admin, User }\nexport type UserId = string;\nexport class HttpClient {\n  sendRequest(): void {}\n}\nexport function createClient() {}\nexport const parsePayload = (raw: string) => raw;\n",
        )
        .unwrap();

        fs::write(
            root.path().join("src/widget.tsx"),
            "export function AppWidget() {\n  return <div />;\n}\n",
        )
        .unwrap();

        fs::write(
            root.path().join("src/util.js"),
            "class CacheStore {\n  getItem(k) { return k; }\n}\nfunction formatLabel(x) { return x; }\nconst computeHash = (s) => s.length;\n",
        )
        .unwrap();

        fs::write(
            root.path().join("src/worker.py"),
            "class JobWorker:\n    def execute(self, job):\n        return job\n\ndef start_worker():\n    pass\n",
        )
        .unwrap();

        fs::write(
            root.path().join("src/server.go"),
            "package main\n\ntype Handler interface {\n\tServe()\n}\n\ntype Server struct {\n\tPort int\n}\n\nfunc (s *Server) Start() {}\n\nfunc main() {}\n",
        )
        .unwrap();

        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let symbols = index_symbols(&sandbox, None, None, 200).expect("index all langs");

        let assert_sym = |path: &str, kind: SymbolKind, name: &str, expected_line: usize| {
            let found = symbols
                .iter()
                .find(|s| s.path == path && s.kind == kind && s.name == name);
            assert!(
                found.is_some(),
                "missing ({path}, {kind:?}, {name}); all={symbols:?}"
            );
            assert_eq!(
                found.unwrap().line,
                expected_line,
                "wrong line for ({path}, {kind:?}, {name})"
            );
        };

        // Rust
        assert_sym("src/engine.rs", SymbolKind::TypeAlias, "EngineId", 1);
        assert_sym("src/engine.rs", SymbolKind::Struct, "Engine", 2);
        assert_sym("src/engine.rs", SymbolKind::Enum, "State", 3);
        assert_sym("src/engine.rs", SymbolKind::Trait, "Runnable", 4);
        assert_sym("src/engine.rs", SymbolKind::Method, "run", 5);
        assert_sym("src/engine.rs", SymbolKind::Impl, "Runnable for Engine", 7);
        assert_sym("src/engine.rs", SymbolKind::Function, "boot_engine", 10);

        // TypeScript + TSX
        assert_sym("src/client.ts", SymbolKind::Interface, "ApiClient", 1);
        assert_sym("src/client.ts", SymbolKind::Method, "fetchData", 2);
        assert_sym("src/client.ts", SymbolKind::Enum, "Role", 4);
        assert_sym("src/client.ts", SymbolKind::TypeAlias, "UserId", 5);
        assert_sym("src/client.ts", SymbolKind::Class, "HttpClient", 6);
        assert_sym("src/client.ts", SymbolKind::Method, "sendRequest", 7);
        assert_sym("src/client.ts", SymbolKind::Function, "createClient", 9);
        assert_sym("src/client.ts", SymbolKind::Function, "parsePayload", 10);
        assert_sym("src/widget.tsx", SymbolKind::Function, "AppWidget", 1);

        // JavaScript
        assert_sym("src/util.js", SymbolKind::Class, "CacheStore", 1);
        assert_sym("src/util.js", SymbolKind::Method, "getItem", 2);
        assert_sym("src/util.js", SymbolKind::Function, "formatLabel", 4);
        assert_sym("src/util.js", SymbolKind::Function, "computeHash", 5);

        // Python
        assert_sym("src/worker.py", SymbolKind::Class, "JobWorker", 1);
        assert_sym("src/worker.py", SymbolKind::Method, "execute", 2);
        assert_sym("src/worker.py", SymbolKind::Function, "start_worker", 5);

        // Go
        assert_sym("src/server.go", SymbolKind::Interface, "Handler", 3);
        assert_sym("src/server.go", SymbolKind::Struct, "Server", 7);
        assert_sym("src/server.go", SymbolKind::Method, "Start", 11);
        assert_sym("src/server.go", SymbolKind::Function, "main", 13);
    }

    #[test]
    fn real_stdio_lsp_client_and_mutsuki_tools_end_to_end() {
        let fixture_dir = tempdir().expect("lsp fixture dir");
        let server_bin = compile_stdio_lsp_fixture(fixture_dir.path());

        let home = tempdir().expect("lilia home");
        let workspace = tempdir().expect("workspace");
        fs::create_dir_all(workspace.path().join("src")).unwrap();
        fs::write(
            workspace.path().join("src/main.rs"),
            "fn helper() -> i32 { 42 }\nfn main() { let _ = helper(); }\n",
        )
        .unwrap();

        let store = LspConfigStore::new(home.path());
        store
            .upsert_server(LspServerConfig {
                language_id: "rust".into(),
                command: server_bin.to_string_lossy().into_owned(),
                args: Vec::new(),
                extensions: vec!["rs".into()],
                enabled: true,
                timeout_ms: 5_000,
                initialization_options: None,
            })
            .expect("save lsp.json");
        assert!(store.config_path().exists());

        let lsp_manager = Arc::new(LspManager::from_lilia_home(home.path()).expect("load lsp mgr"));
        let config =
            CodingPluginConfig::new(workspace.path()).with_lsp_manager(Arc::clone(&lsp_manager));
        let mut loaded = tools_plugin(config).build();
        let mut runner = loaded.runners.pop().expect("coding runner");

        // 1. coding.lsp_diagnostics triggers didOpen and captures publishDiagnostics
        let diag_req = AgentToolExecuteRequest {
            call_id: Some("lsp-diag-1".into()),
            name: "coding.lsp_diagnostics".into(),
            input: json!({ "path": "src/main.rs" }),
            session_id: Some("sess-lsp".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let diag_res = run_single_task(
            &mut runner,
            Task::new(
                "task-lsp-diag",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(diag_req).unwrap(),
            ),
        )
        .expect("lsp_diagnostics succeeds");
        let diag_out = diag_res.output.expect("diag output");
        assert_eq!(diag_out["files"][0]["path"], "src/main.rs");
        assert_eq!(
            diag_out["files"][0]["diagnostics"][0]["message"],
            "unused binding detected by fixture LSP"
        );
        assert_eq!(diag_out["files"][0]["diagnostics"][0]["severity"], 2);

        // 2. coding.lsp_definition
        let def_req = AgentToolExecuteRequest {
            call_id: Some("lsp-def-1".into()),
            name: "coding.lsp_definition".into(),
            input: json!({ "path": "src/main.rs", "line": 1, "character": 20 }),
            session_id: Some("sess-lsp".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let def_res = run_single_task(
            &mut runner,
            Task::new(
                "task-lsp-def",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(def_req).unwrap(),
            ),
        )
        .expect("lsp_definition succeeds");
        let def_out = def_res.output.expect("def output");
        assert_eq!(def_out["locations"][0]["path"], "src/main.rs");
        assert_eq!(def_out["locations"][0]["range"]["start"]["line"], 0);
        assert_eq!(def_out["locations"][0]["range"]["start"]["character"], 3);

        // 3. coding.lsp_references
        let refs_req = AgentToolExecuteRequest {
            call_id: Some("lsp-refs-1".into()),
            name: "coding.lsp_references".into(),
            input: json!({ "path": "src/main.rs", "line": 0, "character": 3, "include_declaration": true }),
            session_id: Some("sess-lsp".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let refs_res = run_single_task(
            &mut runner,
            Task::new(
                "task-lsp-refs",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(refs_req).unwrap(),
            ),
        )
        .expect("lsp_references succeeds");
        let refs_out = refs_res.output.expect("refs output");
        assert_eq!(refs_out["locations"].as_array().unwrap().len(), 2);

        // 4. coding.lsp_hover
        let hover_req = AgentToolExecuteRequest {
            call_id: Some("lsp-hover-1".into()),
            name: "coding.lsp_hover".into(),
            input: json!({ "path": "src/main.rs", "line": 0, "character": 3 }),
            session_id: Some("sess-lsp".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let hover_res = run_single_task(
            &mut runner,
            Task::new(
                "task-lsp-hover",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(hover_req).unwrap(),
            ),
        )
        .expect("lsp_hover succeeds");
        let hover_out = hover_res.output.expect("hover output");
        assert_eq!(
            hover_out["hover"]["contents"],
            "```rust\nfn helper() -> i32\n```"
        );

        // 5. Apply patch via coding.apply_patch notifies active LSP server and supports files > 256 KiB
        let patch_req = AgentToolExecuteRequest {
            call_id: Some("lsp-patch-1".into()),
            name: "coding.apply_patch".into(),
            input: json!({
                "path": "src/main.rs",
                "edits": [{ "search": "42", "replace": "99" }]
            }),
            session_id: Some("sess-lsp".into()),
            approval: Some(approval_for_patch(
                "sess-lsp",
                "turn-1",
                "lsp-patch-1",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        run_single_task(
            &mut runner,
            Task::new(
                "task-lsp-patch",
                CODING_TOOL_PROTOCOL,
                serde_json::to_value(patch_req).unwrap(),
            ),
        )
        .expect("apply_patch with active LSP succeeds");

        let sandbox = WorkspaceSandbox::new(workspace.path()).expect("sandbox");
        let large_text = format!("{}TARGET_NEEDLE\n", "a".repeat(300 * 1024));
        fs::write(workspace.path().join("large.txt"), &large_text).unwrap();
        let patched = apply_patch_edits(
            &sandbox,
            "large.txt",
            &[PatchEdit {
                search: "TARGET_NEEDLE".into(),
                replace: "PATCHED_NEEDLE".into(),
            }],
        )
        .expect("patch succeeds on >256KiB file");
        assert_eq!(patched.edits_applied, 1);
        assert!(
            fs::read_to_string(workspace.path().join("large.txt"))
                .unwrap()
                .ends_with("PATCHED_NEEDLE\n")
        );

        lsp_manager
            .notify_document_saved(&sandbox, "src/main.rs")
            .expect("didSave succeeds");
        assert!(
            lsp_manager
                .close_document(&sandbox, "src/main.rs")
                .expect("didClose succeeds")
        );
        assert!(
            !lsp_manager
                .close_document(&sandbox, "src/main.rs")
                .expect("closing already-closed doc returns false")
        );

        // 6. Cold-start workDoneProgress / $/progress delays diagnostics past 1200ms without returning empty
        let pushed_diags =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::<LspFileDiagnostics>::new()));
        let pushed_ref = std::sync::Arc::clone(&pushed_diags);
        lsp_manager.set_diagnostics_callback(Some(std::sync::Arc::new(move |diag| {
            if let Ok(mut guard) = pushed_ref.lock() {
                guard.push(diag);
            }
        })));

        fs::write(workspace.path().join("src/slow.rs"), "pub fn slow() {}\n").unwrap();
        let slow_diags = lsp_manager
            .diagnostics(&sandbox, Some("src/slow.rs"))
            .expect("slow diagnostics waits for $/progress end");
        assert_eq!(slow_diags.len(), 1);
        assert_eq!(slow_diags[0].path.as_deref(), Some("src/slow.rs"));
        assert_eq!(
            slow_diags[0].diagnostics[0].message,
            "cold-start indexing diagnostic"
        );
        // The callback runs on the reader thread, after the diagnostics above become readable.
        let pushed_slow = || {
            pushed_diags
                .lock()
                .unwrap()
                .iter()
                .any(|d| d.path.as_deref() == Some("src/slow.rs"))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !pushed_slow() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            pushed_slow(),
            "diagnostics push callback must receive publishDiagnostics events"
        );

        // 7. In-memory sync + completion + hover_with_content without touching disk + Tree-sitter outline
        let unsaved = "pub fn live_buf() -> i32 { helper() }\nfn helper() -> i32 { 7 }\n";
        lsp_manager
            .sync_open_document(&sandbox, "src/slow.rs", unsaved)
            .expect("sync open unsaved buffer");
        lsp_manager
            .notify_document_changed(&sandbox, "src/slow.rs", &format!("{unsaved}// edited\n"))
            .expect("notify changed unsaved buffer");
        let completions = lsp_manager
            .completion(&sandbox, "src/slow.rs", Some(unsaved), 0, 27)
            .expect("completion");
        assert!(completions.iter().any(|c| c.label == "helper_fn"));
        let hover = lsp_manager
            .hover_with_content(&sandbox, "src/slow.rs", Some(unsaved), 0, 27)
            .expect("hover_with_content")
            .expect("hover result");
        assert!(hover.contents.contains("fn helper() -> i32"));
        let outline = extract_file_outline("src/slow.rs", unsaved);
        assert!(outline.iter().any(|s| s.name == "live_buf"));
        assert!(outline.iter().any(|s| s.name == "helper"));

        let missing_cfg = LspServerConfig {
            language_id: "nonexistent".into(),
            command: "definitely_missing_lsp_binary_xyz_123".into(),
            args: Vec::new(),
            extensions: vec!["xyz".into()],
            enabled: true,
            timeout_ms: 1000,
            initialization_options: None,
        };
        assert!(!lsp_manager.is_server_available(&missing_cfg));

        lsp_manager.shutdown_all();
    }

    #[test]
    fn git_log_stash_and_remote_fetch_pull_push_work_against_local_bare_repo() {
        let remote_dir = tempdir().expect("remote bare tempdir");
        assert!(
            Command::new("git")
                .args(["init", "--bare"])
                .current_dir(remote_dir.path())
                .status()
                .expect("git init --bare")
                .success()
        );

        let repo_a = tempdir().expect("repo_a tempdir");
        init_temp_git_repo(repo_a.path());
        let remote_url = remote_dir.path().to_string_lossy().into_owned();
        assert!(
            Command::new("git")
                .args(["remote", "add", "origin", &remote_url])
                .current_dir(repo_a.path())
                .status()
                .expect("git remote add")
                .success()
        );

        let sandbox_a = WorkspaceSandbox::new(repo_a.path()).expect("sandbox_a");
        let status_a = git_status(&sandbox_a).expect("status_a");
        let branch = status_a.branch.clone().expect("branch name");

        // Stash push, list, pop
        fs::write(repo_a.path().join("src/lib.rs"), "pub fn stashed() {}\n").expect("modify");
        let stashed_status =
            git_stash_push(&sandbox_a, Some("wip change"), false).expect("stash push");
        assert!(stashed_status.unstaged.is_empty());
        let stashes = git_stash_list(&sandbox_a).expect("stash list");
        assert_eq!(stashes.len(), 1);
        assert_eq!(stashes[0].index, 0);
        assert!(stashes[0].message.contains("wip change"));

        let popped_status = git_stash_pop(&sandbox_a, Some(0)).expect("stash pop");
        assert_eq!(popped_status.unstaged, vec!["src/lib.rs"]);
        assert!(
            git_stash_list(&sandbox_a)
                .expect("stash list empty")
                .is_empty()
        );

        // Commit and push to bare remote
        git_stage_all(&sandbox_a).expect("stage");
        git_commit(&sandbox_a, "feat: add stashed fn").expect("commit");
        let log_entries = git_log(&sandbox_a, 5, None).expect("git_log");
        assert_eq!(log_entries.len(), 2);
        assert_eq!(log_entries[0].subject, "feat: add stashed fn");

        let pushed = git_push(&sandbox_a, Some("origin"), Some(&branch), true).expect("git_push");
        assert_eq!(pushed.operation, "push");

        // Clone into repo_b, make commit in repo_a, fetch & pull in repo_b
        let repo_b = tempdir().expect("repo_b tempdir");
        assert!(
            Command::new("git")
                .args(["clone", &remote_url, "."])
                .current_dir(repo_b.path())
                .status()
                .expect("git clone")
                .success()
        );
        let sandbox_b = WorkspaceSandbox::new(repo_b.path()).expect("sandbox_b");

        fs::write(repo_a.path().join("src/lib.rs"), "pub fn pulled() {}\n").expect("modify a");
        git_stage_all(&sandbox_a).expect("stage a");
        git_commit(&sandbox_a, "feat: update for pull").expect("commit a");
        git_push(&sandbox_a, Some("origin"), Some(&branch), false).expect("push a2");

        let fetched = git_fetch(&sandbox_b, Some("origin"), true).expect("git_fetch");
        assert_eq!(fetched.operation, "fetch");
        let pulled = git_pull(&sandbox_b, Some("origin"), Some(&branch), false).expect("git_pull");
        assert_eq!(pulled.operation, "pull");
        assert_eq!(
            fs::read_to_string(repo_b.path().join("src/lib.rs"))
                .unwrap()
                .replace("\r\n", "\n"),
            "pub fn pulled() {}\n"
        );
    }

    #[test]
    fn code_index_respects_gitignore_and_caches_incrementally() {
        let root = tempdir().expect("index tempdir");
        fs::create_dir_all(root.path().join("src")).expect("create src");
        fs::create_dir_all(root.path().join("ignored_gen")).expect("create ignored_gen");
        fs::write(root.path().join(".gitignore"), "ignored_gen/\n*.skip.rs\n")
            .expect("write gitignore");
        fs::write(root.path().join("src/lib.rs"), "pub fn cached_fn() {}\n").expect("write lib");
        fs::write(
            root.path().join("src/skip.skip.rs"),
            "pub fn skipped_by_glob() {}\n",
        )
        .expect("write skip.skip.rs");
        fs::write(
            root.path().join("ignored_gen/gen.rs"),
            "pub fn ignored_dir_fn() {}\n",
        )
        .expect("write ignored_gen");

        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let mut cache = SymbolIndexCache::new();

        // First pass: cache miss
        let res1 = index_symbols_with_cache(&sandbox, None, None, 50, 1024 * 1024, &mut cache)
            .expect("index 1");
        assert_eq!(res1.symbols.len(), 1);
        assert_eq!(res1.symbols[0].name, "cached_fn");
        assert_eq!(cache.stats().misses, 1);
        assert_eq!(cache.stats().mtime_hits, 0);

        // Second pass without edits: mtime hit
        let res2 = index_symbols_with_cache(&sandbox, None, None, 50, 1024 * 1024, &mut cache)
            .expect("index 2");
        assert_eq!(res2.symbols, res1.symbols);
        assert_eq!(cache.stats().mtime_hits, 1);

        // Rewrite identical bytes after brief sleep to bump mtime: content hash hit
        std::thread::sleep(std::time::Duration::from_millis(25));
        fs::write(root.path().join("src/lib.rs"), "pub fn cached_fn() {}\n").expect("touch same");
        let res3 = index_symbols_with_cache(&sandbox, None, None, 50, 1024 * 1024, &mut cache)
            .expect("index 3");
        assert_eq!(res3.symbols, res1.symbols);
        assert!(cache.stats().hash_hits >= 1 || cache.stats().mtime_hits >= 2);

        // Modify content: cache invalidates and picks up new symbol
        std::thread::sleep(std::time::Duration::from_millis(25));
        fs::write(
            root.path().join("src/lib.rs"),
            "pub fn cached_fn() {}\npub fn updated_fn() {}\n",
        )
        .expect("modify content");
        let res4 = index_symbols_with_cache(&sandbox, None, None, 50, 1024 * 1024, &mut cache)
            .expect("index 4");
        assert!(res4.symbols.iter().any(|s| s.name == "updated_fn"));
    }

    fn compile_stdio_lsp_fixture(dir: &Path) -> PathBuf {
        let src_path = dir.join("lsp_stdio_fixture.rs");
        let bin_name = if cfg!(windows) {
            "lsp_stdio_fixture.exe"
        } else {
            "lsp_stdio_fixture"
        };
        let bin_path = dir.join(bin_name);
        let source = r#"
use std::io::{self, BufRead, BufReader, Read, Write};

fn write_frame(stdout: &mut impl Write, body: &str) {
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let _ = stdout.write_all(header.as_bytes());
    let _ = stdout.write_all(body.as_bytes());
    let _ = stdout.flush();
}

fn read_frame(reader: &mut impl BufRead) -> Option<String> {
    let mut len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            if len.is_some() { break; }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().ok();
            }
        }
    }
    let mut buf = vec![0u8; len?];
    reader.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn extract_id(msg: &str) -> Option<String> {
    let key = "\"id\":";
    let start = msg.find(key)? + key.len();
    let rest = msg[start..].trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    if end == 0 { None } else { Some(rest[..end].to_owned()) }
}

fn extract_str(msg: &str, field: &str) -> Option<String> {
    let key = format!("\"{field}\":\"");
    let start = msg.find(&key)? + key.len();
    let rest = &msg[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn main() {
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut stdout = io::stdout();
    let mut last_uri = String::new();

    while let Some(msg) = read_frame(&mut reader) {
        if msg.contains("\"method\":\"initialize\"") {
            if let Some(id) = extract_id(&msg) {
                write_frame(&mut stdout, &format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"capabilities\":{{\"textDocumentSync\":1,\"definitionProvider\":true,\"referencesProvider\":true,\"hoverProvider\":true}}}}}}"
                ));
            }
        } else if msg.contains("\"method\":\"textDocument/didOpen\"") || msg.contains("\"method\":\"textDocument/didChange\"") {
            if let Some(uri) = extract_str(&msg, "uri") {
                last_uri = uri.clone();
                if uri.ends_with("slow.rs") {
                    write_frame(&mut stdout, "{\"jsonrpc\":\"2.0\",\"id\":9001,\"method\":\"window/workDoneProgress/create\",\"params\":{\"token\":\"idx-1\"}}");
                    write_frame(&mut stdout, "{\"jsonrpc\":\"2.0\",\"method\":\"$/progress\",\"params\":{\"token\":\"idx-1\",\"value\":{\"kind\":\"begin\",\"title\":\"Indexing\"}}}");
                    std::thread::sleep(std::time::Duration::from_millis(1450));
                    write_frame(&mut stdout, "{\"jsonrpc\":\"2.0\",\"method\":\"$/progress\",\"params\":{\"token\":\"idx-1\",\"value\":{\"kind\":\"end\"}}}");
                    write_frame(&mut stdout, &format!(
                        "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{{\"uri\":\"{uri}\",\"diagnostics\":[{{\"range\":{{\"start\":{{\"line\":0,\"character\":0}},\"end\":{{\"line\":0,\"character\":3}}}},\"severity\":2,\"source\":\"fixture-lsp\",\"code\":\"cold\",\"message\":\"cold-start indexing diagnostic\"}}]}}}}"
                    ));
                } else {
                    write_frame(&mut stdout, &format!(
                        "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{{\"uri\":\"{uri}\",\"diagnostics\":[{{\"range\":{{\"start\":{{\"line\":1,\"character\":16}},\"end\":{{\"line\":1,\"character\":17}}}},\"severity\":2,\"source\":\"fixture-lsp\",\"code\":\"unused\",\"message\":\"unused binding detected by fixture LSP\"}}]}}}}"
                    ));
                }
            }
        } else if msg.contains("\"method\":\"textDocument/didClose\"") {
            // Acknowledge cleanly without crashing.
        } else if msg.contains("\"method\":\"textDocument/definition\"") {
            if let Some(id) = extract_id(&msg) {
                let uri = extract_str(&msg, "uri").unwrap_or_else(|| last_uri.clone());
                write_frame(&mut stdout, &format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":[{{\"uri\":\"{uri}\",\"range\":{{\"start\":{{\"line\":0,\"character\":3}},\"end\":{{\"line\":0,\"character\":9}}}}}}]}}"
                ));
            }
        } else if msg.contains("\"method\":\"textDocument/references\"") {
            if let Some(id) = extract_id(&msg) {
                let uri = extract_str(&msg, "uri").unwrap_or_else(|| last_uri.clone());
                write_frame(&mut stdout, &format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":[{{\"uri\":\"{uri}\",\"range\":{{\"start\":{{\"line\":0,\"character\":3}},\"end\":{{\"line\":0,\"character\":9}}}}}},{{\"uri\":\"{uri}\",\"range\":{{\"start\":{{\"line\":1,\"character\":20}},\"end\":{{\"line\":1,\"character\":26}}}}}}]}}"
                ));
            }
        } else if msg.contains("\"method\":\"textDocument/hover\"") {
            if let Some(id) = extract_id(&msg) {
                write_frame(&mut stdout, &format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"contents\":{{\"kind\":\"markdown\",\"value\":\"```rust\\nfn helper() -> i32\\n```\"}}}}}}"
                ));
            }
        } else if msg.contains("\"method\":\"textDocument/completion\"") {
            if let Some(id) = extract_id(&msg) {
                write_frame(&mut stdout, &format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":[{{\"label\":\"helper_fn\",\"kind\":3,\"detail\":\"fn() -> i32\"}}]}}"
                ));
            }
        } else if msg.contains("\"method\":\"shutdown\"") {
            if let Some(id) = extract_id(&msg) {
                write_frame(&mut stdout, &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":null}}"));
            }
        } else if msg.contains("\"method\":\"exit\"") {
            break;
        }
    }
}
"#;
        fs::write(&src_path, source).expect("write lsp fixture rs");
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        let output = Command::new(&rustc)
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("compile lsp fixture");
        assert!(
            output.status.success(),
            "rustc failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        bin_path
    }

    #[test]
    fn git_status_parsers_separate_unmerged_conflicts_and_parse_ahead_behind() {
        let porcelain_v1 = b"## main...origin/main [ahead 3, behind 2]\0UU conflict.rs\0AA both_added.rs\0DD both_del.rs\0AU added_us.rs\0UA added_them.rs\0DU del_us.rs\0UD del_them.rs\0M  staged.rs\0 M unstaged.rs\0?? new.rs\0";
        let detailed = parse_git_status_porcelain_z_detailed(porcelain_v1);
        assert_eq!(detailed.branch.as_deref(), Some("main"));
        assert_eq!(detailed.upstream.as_deref(), Some("origin/main"));
        assert_eq!(detailed.ahead, 3);
        assert_eq!(detailed.behind, 2);
        assert_eq!(detailed.staged, vec!["staged.rs"]);
        assert_eq!(detailed.unstaged, vec!["unstaged.rs"]);
        assert_eq!(detailed.untracked, vec!["new.rs"]);
        assert_eq!(
            detailed.unmerged,
            vec![
                GitStatusEntry {
                    path: "added_them.rs".into(),
                    status: "UA".into(),
                },
                GitStatusEntry {
                    path: "added_us.rs".into(),
                    status: "AU".into(),
                },
                GitStatusEntry {
                    path: "both_added.rs".into(),
                    status: "AA".into(),
                },
                GitStatusEntry {
                    path: "both_del.rs".into(),
                    status: "DD".into(),
                },
                GitStatusEntry {
                    path: "conflict.rs".into(),
                    status: "UU".into(),
                },
                GitStatusEntry {
                    path: "del_them.rs".into(),
                    status: "UD".into(),
                },
                GitStatusEntry {
                    path: "del_us.rs".into(),
                    status: "DU".into(),
                },
            ]
        );
    }

    #[test]
    fn git_conflict_resolution_abort_rebase_worktree_existing_branch_amend_and_stash_ops() {
        let remote_dir = tempdir().expect("remote bare tempdir");
        assert!(
            Command::new("git")
                .args(["init", "--bare"])
                .current_dir(remote_dir.path())
                .status()
                .expect("git init --bare")
                .success()
        );

        let repo = tempdir().expect("repo tempdir");
        init_temp_git_repo(repo.path());
        let remote_url = remote_dir.path().to_string_lossy().into_owned();
        run_git(repo.path(), &["remote", "add", "origin", &remote_url]);

        let sandbox = WorkspaceSandbox::new(repo.path()).expect("sandbox");
        let base_branch = git_status(&sandbox)
            .expect("initial status")
            .branch
            .expect("base branch");

        // Push base branch, then create a local commit and a diverging remote commit to test ahead/behind.
        git_push(&sandbox, None, None, true).expect("set_upstream push on base branch");

        let remote_clone = tempdir().expect("remote clone");
        assert!(
            Command::new("git")
                .args(["clone", &remote_url, "."])
                .current_dir(remote_clone.path())
                .status()
                .expect("clone")
                .success()
        );
        run_git(
            remote_clone.path(),
            &["config", "user.email", "peer@example.com"],
        );
        run_git(remote_clone.path(), &["config", "user.name", "Peer"]);
        fs::write(remote_clone.path().join("peer.txt"), "peer\n").unwrap();
        run_git(remote_clone.path(), &["add", "peer.txt"]);
        run_git(remote_clone.path(), &["commit", "-m", "peer commit"]);
        run_git(remote_clone.path(), &["push", "origin", &base_branch]);

        fs::write(repo.path().join("local.txt"), "local v1\n").unwrap();
        git_stage_file(&sandbox, "local.txt").expect("stage local");
        let c1 = git_commit_with_options(&sandbox, "local commit 1", false).expect("commit");
        fs::write(repo.path().join("local.txt"), "local v2\n").unwrap();
        git_stage_file(&sandbox, "local.txt").expect("stage amend");
        let c2 = git_commit_with_options(&sandbox, "local commit amended", true).expect("amend");
        assert_ne!(c1.commit_hash, c2.commit_hash);
        assert_eq!(
            git_log(&sandbox, 1, None).expect("log")[0].subject,
            "local commit amended"
        );

        git_fetch(&sandbox, Some("origin"), false).expect("fetch");
        let detailed = git_status_detailed(&sandbox).expect("detailed status");
        assert_eq!(detailed.ahead, 1);
        assert_eq!(detailed.behind, 1);
        let branch_details = git_list_branch_details(&sandbox).expect("branch details");
        let cur_detail = branch_details
            .iter()
            .find(|b| b.name == base_branch)
            .expect("current branch detail");
        assert_eq!(cur_detail.ahead, 1);
        assert_eq!(cur_detail.behind, 1);
        let remote_branches =
            git_list_remote_branches(&sandbox, Some("origin")).expect("remote branches");
        assert!(
            remote_branches
                .iter()
                .any(|rb| rb.remote == "origin" && rb.branch == base_branch)
        );

        // Stash apply, show, and drop.
        fs::write(repo.path().join("README.md"), "# Stash Me\n").unwrap();
        git_stash_push(&sandbox, Some("stash-show-test"), false).expect("stash push");
        let shown = git_stash_show(&sandbox, Some(0), DEFAULT_MAX_DIFF_BYTES).expect("stash show");
        assert!(shown.raw_diff.contains("+") && shown.raw_diff.contains("Stash Me"));
        let applied = git_stash_apply(&sandbox, Some(0)).expect("stash apply");
        assert_eq!(applied.unstaged, vec!["README.md"]);
        assert_eq!(git_stash_list(&sandbox).expect("still 1").len(), 1);
        let remaining = git_stash_drop(&sandbox, Some(0)).expect("stash drop");
        assert!(remaining.is_empty());
        git_discard_file(&sandbox, "README.md").expect("restore README");

        // Worktree add on an EXISTING branch (must omit `-b` and succeed), then delete branch after removing worktree.
        git_checkout_branch(&sandbox, "feature/existing-wt", true).expect("create feature branch");
        git_checkout_branch(&sandbox, &base_branch, false).expect("switch back");
        let wt_path = repo.path().join(".wt-existing");
        let created_wt = git_worktree_add(&sandbox, &wt_path, Some("feature/existing-wt"))
            .expect("worktree add existing branch");
        assert_eq!(created_wt.branch.as_deref(), Some("feature/existing-wt"));
        git_worktree_remove(&sandbox, &wt_path, true).expect("worktree remove");
        let branches_after_del =
            git_branch_delete(&sandbox, "feature/existing-wt", false).expect("branch delete");
        assert!(
            !branches_after_del
                .iter()
                .any(|b| b.name == "feature/existing-wt")
        );

        // Merge conflict -> unmerged entry -> merge abort -> merge again -> resolve conflict -> rebase continue.
        git_checkout_branch(&sandbox, "conflict-side", true).expect("create conflict-side");
        fs::write(
            repo.path().join("src/lib.rs"),
            "pub fn val() -> i32 { 2 }\n",
        )
        .unwrap();
        git_stage_file(&sandbox, "src/lib.rs").unwrap();
        git_commit(&sandbox, "side change").unwrap();

        git_checkout_branch(&sandbox, &base_branch, false).unwrap();
        fs::write(
            repo.path().join("src/lib.rs"),
            "pub fn val() -> i32 { 1 }\n",
        )
        .unwrap();
        git_stage_file(&sandbox, "src/lib.rs").unwrap();
        git_commit(&sandbox, "base change").unwrap();

        let merge_fail = Command::new("git")
            .args(["merge", "conflict-side"])
            .current_dir(repo.path())
            .output()
            .expect("git merge");
        assert!(!merge_fail.status.success());

        let conflict_status = git_status_detailed(&sandbox).expect("conflict status");
        assert!(conflict_status.staged.is_empty());
        assert!(conflict_status.unstaged.is_empty());
        assert_eq!(
            conflict_status.unmerged,
            vec![GitStatusEntry {
                path: "src/lib.rs".into(),
                status: "UU".into(),
            }]
        );

        let aborted = git_merge_abort(&sandbox).expect("merge abort");
        assert!(aborted.unmerged.is_empty());

        // Now rebase conflict-side onto base_branch, resolve with Theirs, and continue rebase.
        git_checkout_branch(&sandbox, "conflict-side", false).unwrap();
        let rebase_fail = Command::new("git")
            .args(["rebase", &base_branch])
            .current_dir(repo.path())
            .output()
            .expect("git rebase");
        assert!(!rebase_fail.status.success());

        let resolved = git_resolve_conflict(&sandbox, "src/lib.rs", GitConflictSide::Theirs)
            .expect("resolve theirs");
        assert!(resolved.unmerged.is_empty());
        let after_rebase = git_rebase_continue(&sandbox).expect("rebase continue");
        assert!(after_rebase.unmerged.is_empty());
        assert_eq!(
            fs::read_to_string(repo.path().join("src/lib.rs"))
                .unwrap()
                .trim(),
            "pub fn val() -> i32 { 2 }"
        );
    }

    #[test]
    fn git_status_and_detailed_include_untracked_files_in_new_subdirectories() {
        let repo = tempdir().expect("temp repo");
        run_git(repo.path(), &["init"]);
        run_git(repo.path(), &["config", "user.name", "Lilia"]);
        run_git(repo.path(), &["config", "user.email", "lilia@example.com"]);
        fs::write(repo.path().join("README.md"), "hello\n").expect("write README");
        run_git(repo.path(), &["add", "README.md"]);
        run_git(repo.path(), &["commit", "-m", "init"]);

        fs::create_dir_all(repo.path().join("brand_new_dir/deep")).expect("mkdir");
        fs::write(
            repo.path().join("brand_new_dir/deep/nested.txt"),
            "untracked\n",
        )
        .expect("write untracked");

        let sandbox = WorkspaceSandbox::new(repo.path()).expect("sandbox");
        let status = git_status(&sandbox).expect("git_status");
        assert!(
            status
                .untracked
                .contains(&"brand_new_dir/deep/nested.txt".to_owned()),
            "expected -uall nested path, got: {:?}",
            status.untracked
        );
        let detailed = git_status_detailed(&sandbox).expect("git_status_detailed");
        assert!(
            detailed
                .untracked
                .contains(&"brand_new_dir/deep/nested.txt".to_owned()),
            "expected -uall nested path in detailed status, got: {:?}",
            detailed.untracked
        );
    }
}
