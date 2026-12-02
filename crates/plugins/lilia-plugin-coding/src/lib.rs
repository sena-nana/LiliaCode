pub mod diff;
pub mod git;
pub mod index;
pub mod tools;

use std::path::PathBuf;
use std::sync::Arc;

use lilia_plugin_workspace::{
    DEFAULT_MAX_READ_BYTES, StaticWorkspaceResolver, WorkspaceError, WorkspaceResolver,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use diff::{DiffFile, DiffHunk, DiffLine, parse_unified_diff};
pub use git::{
    DEFAULT_MAX_DIFF_BYTES, DEFAULT_MAX_GIT_OUTPUT_BYTES, GitDiffResult, GitStatusSnapshot,
    WorktreeInfo, git_diff, git_diff_bounded, git_status, git_worktree_list,
};
pub use index::{
    CodeIndexResult, DEFAULT_MAX_INDEX_FILE_BYTES, DEFAULT_MAX_INDEX_RESULTS, SymbolEntry,
    SymbolKind, index_symbols, index_symbols_bounded,
};
pub use tools::{
    CODING_TOOL_PROTOCOL, CONTEXT_PLUGIN_ID, CONTEXT_PROVIDER_ID, CodingContextRunner,
    CodingToolProtocol, CodingToolRunner, PLUGIN_ID, PatchApplyResult, PatchEdit, TOOLS_RUNNER_ID,
    apply_patch_edits, collect_context_items, context_plugin, execute_tool_request,
    tool_descriptors, tools_plugin,
};

/// Structured errors produced by coding, git, diff, indexing, and patch operations.
#[derive(Debug, Error)]
pub enum CodingError {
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
            Self::InvalidPatch { .. } => "coding.invalid_patch",
            Self::InvalidInput(_) => "agent.invalid_input",
            Self::Io(_) => "coding.io",
        }
    }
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
        }
    }

    pub fn with_resolver(mut self, resolver: Arc<dyn WorkspaceResolver>) -> Self {
        self.resolver = Some(resolver);
        self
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
        assert_eq!(descriptors.len(), 5);
        let by_name: std::collections::BTreeMap<_, _> = descriptors
            .into_iter()
            .map(|tool| (tool.name.clone(), tool))
            .collect();

        for read_tool in [
            "coding.git_status",
            "coding.git_diff",
            "coding.git_worktree_list",
            "coding.code_index",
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
}
