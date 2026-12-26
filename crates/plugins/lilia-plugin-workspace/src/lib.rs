pub mod context;
mod rule_imports;
pub mod sandbox;
pub mod tools;

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use context::{
    CONTEXT_PLUGIN_ID, CONTEXT_PROVIDER_ID, TREE_CONTEXT_PLUGIN_ID, TREE_CONTEXT_PROVIDER_ID,
    WorkspaceContextRunner, WorkspaceTreeContextRunner, collect_context_items,
    collect_static_rules_context_items, collect_tree_context_item, context_plugin,
    tree_context_plugin,
};
pub use sandbox::{
    BoundedLineRangeRead, BoundedRead, BoundedTextRead, DEFAULT_MAX_READ_BYTES,
    StaticWorkspaceResolver, WorkspaceCreateDirResult, WorkspaceDeleteResult, WorkspaceEditResult,
    WorkspaceEntry, WorkspaceEntryKind, WorkspaceError, WorkspaceFileReadResult,
    WorkspaceGlobResult, WorkspaceListResult, WorkspaceRenameResult, WorkspaceResolver,
    WorkspaceSandbox, WorkspaceSearchContextLine, WorkspaceSearchMatch, WorkspaceSearchOptions,
    WorkspaceSearchResult, WorkspaceSkippedFile, WorkspaceTreeEntry, WorkspaceWriteResult,
    hold_file_changes,
};
pub use tools::{
    PLUGIN_ID, TOOLS_RUNNER_ID, WORKSPACE_TOOL_PROTOCOL, WorkspaceToolProtocol,
    WorkspaceToolRunner, execute_tool_request, tool_descriptors, tools_plugin,
};

/// Configuration for the LiliaCode workspace tools and context provider plugins.
#[derive(Clone, Serialize, Deserialize)]
pub struct WorkspacePluginConfig {
    pub workspace_root: PathBuf,
    pub max_read_bytes: usize,
    pub max_list_entries: usize,
    pub max_search_matches: usize,
    pub max_search_file_bytes: usize,
    pub max_context_entries: usize,
    pub max_agents_excerpt_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lilia_home: Option<PathBuf>,
    /// User profile directory whose `.claude/CLAUDE.md` is added to the rules context.
    /// Nothing under the user profile is read while this is unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_home: Option<PathBuf>,
    #[serde(skip)]
    resolver: Option<Arc<dyn WorkspaceResolver>>,
}

impl std::fmt::Debug for WorkspacePluginConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspacePluginConfig")
            .field("workspace_root", &self.workspace_root)
            .field("max_read_bytes", &self.max_read_bytes)
            .field("max_list_entries", &self.max_list_entries)
            .field("max_search_matches", &self.max_search_matches)
            .field("max_search_file_bytes", &self.max_search_file_bytes)
            .field("max_context_entries", &self.max_context_entries)
            .field("max_agents_excerpt_bytes", &self.max_agents_excerpt_bytes)
            .field("lilia_home", &self.lilia_home)
            .field("user_home", &self.user_home)
            .field("has_custom_resolver", &self.resolver.is_some())
            .finish()
    }
}

impl PartialEq for WorkspacePluginConfig {
    fn eq(&self, other: &Self) -> bool {
        self.workspace_root == other.workspace_root
            && self.max_read_bytes == other.max_read_bytes
            && self.max_list_entries == other.max_list_entries
            && self.max_search_matches == other.max_search_matches
            && self.max_search_file_bytes == other.max_search_file_bytes
            && self.max_context_entries == other.max_context_entries
            && self.max_agents_excerpt_bytes == other.max_agents_excerpt_bytes
            && self.lilia_home == other.lilia_home
            && self.user_home == other.user_home
    }
}

impl Eq for WorkspacePluginConfig {}

impl WorkspacePluginConfig {
    /// Creates a configuration bound to `workspace_root` with conservative default limits.
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            max_read_bytes: DEFAULT_MAX_READ_BYTES,
            max_list_entries: 200,
            max_search_matches: 100,
            max_search_file_bytes: 512 * 1024,
            max_context_entries: 64,
            max_agents_excerpt_bytes: 12 * 1024,
            lilia_home: None,
            user_home: None,
            resolver: None,
        }
    }

    pub fn with_lilia_home(mut self, lilia_home: impl Into<PathBuf>) -> Self {
        self.lilia_home = Some(lilia_home.into());
        self
    }

    pub fn with_user_home(mut self, user_home: impl Into<PathBuf>) -> Self {
        self.user_home = Some(user_home.into());
        self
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

    pub fn with_max_list_entries(mut self, max_list_entries: usize) -> Self {
        self.max_list_entries = max_list_entries;
        self
    }

    pub fn with_max_search_matches(mut self, max_search_matches: usize) -> Self {
        self.max_search_matches = max_search_matches;
        self
    }

    pub fn with_max_context_entries(mut self, max_context_entries: usize) -> Self {
        self.max_context_entries = max_context_entries;
        self
    }

    pub fn with_max_agents_excerpt_bytes(mut self, max_agents_excerpt_bytes: usize) -> Self {
        self.max_agents_excerpt_bytes = max_agents_excerpt_bytes;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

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

    fn approval_for_tool(
        session_id: &str,
        turn_id: &str,
        call_id: &str,
        tool: &str,
        version: u64,
        decision: PermissionDecisionKind,
    ) -> AgentToolApproval {
        AgentToolApproval {
            request: PermissionRequest {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: call_id.to_owned(),
                tool: tool.to_owned(),
                side_effect: ToolSideEffect::WorkspaceWrite,
                summary: format!("Execute {tool}"),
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

    fn approval_for_write(
        session_id: &str,
        turn_id: &str,
        call_id: &str,
        version: u64,
        decision: PermissionDecisionKind,
    ) -> AgentToolApproval {
        approval_for_tool(
            session_id,
            turn_id,
            call_id,
            "workspace.write_file",
            version,
            decision,
        )
    }

    fn try_create_symlink(original: &Path, link: &Path, is_dir: bool) -> bool {
        #[cfg(unix)]
        let result = {
            let _ = is_dir;
            std::os::unix::fs::symlink(original, link)
        };
        #[cfg(windows)]
        let result = if is_dir {
            std::os::windows::fs::symlink_dir(original, link)
        } else {
            std::os::windows::fs::symlink_file(original, link)
        };
        result.is_ok()
    }

    #[test]
    fn sandbox_rejects_parent_traversal_and_out_of_root_paths() {
        let root = tempdir().expect("workspace tempdir");
        let outside = tempdir().expect("outside tempdir");
        let outside_file = outside.path().join("secret.txt");
        fs::write(&outside_file, "top-secret").expect("write outside");
        fs::create_dir_all(root.path().join("src")).expect("create src");
        fs::write(root.path().join("src/lib.rs"), "pub fn ok() {}\n").expect("write inside");

        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");

        for traversal in [
            "..",
            "../secret.txt",
            "src/../../secret.txt",
            "src/../lib.rs",
        ] {
            let err = sandbox.resolve_existing(traversal).unwrap_err();
            assert!(
                matches!(err, WorkspaceError::PathEscape { .. }),
                "expected PathEscape for `{traversal}`, got {err:?}"
            );
            let write_err = sandbox.resolve_for_write(traversal).unwrap_err();
            assert!(
                matches!(write_err, WorkspaceError::PathEscape { .. }),
                "expected PathEscape on write for `{traversal}`, got {write_err:?}"
            );
        }

        let outside_abs = outside_file.to_string_lossy().into_owned();
        assert!(matches!(
            sandbox.resolve_existing(&outside_abs).unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));
        let outside_new = outside
            .path()
            .join("new.txt")
            .to_string_lossy()
            .into_owned();
        assert!(matches!(
            sandbox.resolve_for_write(&outside_new).unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));
        assert!(matches!(
            sandbox.resolve_existing("/etc/passwd").unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));

        // In-root absolute path resolves cleanly back to relative workspace path.
        let in_root_abs = root
            .path()
            .join("src/lib.rs")
            .to_string_lossy()
            .into_owned();
        let resolved = sandbox.resolve_existing(&in_root_abs).expect("in-root abs");
        assert_eq!(sandbox.relative_path(&resolved).unwrap(), "src/lib.rs");
    }

    #[test]
    fn sandbox_rejects_symlink_escapes_and_bounds_reads() {
        let root = tempdir().expect("workspace tempdir");
        let outside = tempdir().expect("outside tempdir");
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "classified").expect("write secret");

        let link_file = root.path().join("leak.txt");
        if try_create_symlink(&secret, &link_file, false) {
            let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
            assert!(matches!(
                sandbox.read_text_bounded("leak.txt", None).unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert!(matches!(
                sandbox.write_atomic("leak.txt", b"overwrite").unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert_eq!(fs::read_to_string(&secret).unwrap(), "classified");
        }

        let link_dir = root.path().join("escape_dir");
        if try_create_symlink(outside.path(), &link_dir, true) {
            let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
            assert!(matches!(
                sandbox
                    .write_atomic("escape_dir/pwned.txt", b"nope")
                    .unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert!(!outside.path().join("pwned.txt").exists());
        }

        let dangling_target = outside.path().join("does_not_exist.txt");
        let dangling_link = root.path().join("dangling.txt");
        if try_create_symlink(&dangling_target, &dangling_link, false) {
            let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
            assert!(matches!(
                sandbox.resolve_existing("dangling.txt").unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert!(matches!(
                sandbox.write_atomic("dangling.txt", b"nope").unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert!(!dangling_target.exists());
        }

        // Bounded read truncates cleanly even across multi-byte UTF-8 boundaries.
        let utf8_path = root.path().join("utf8.txt");
        fs::write(&utf8_path, "abc你好世界").expect("write utf8");
        let sandbox = WorkspaceSandbox::with_max_read_bytes(root.path(), 5).expect("sandbox");
        let read = sandbox
            .read_text_bounded("utf8.txt", None)
            .expect("bounded");
        assert!(read.truncated);
        assert_eq!(read.content, "abc");
        assert_eq!(read.bytes_read, 3);
        assert!(read.total_bytes > 5);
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
            "workspace.read_file",
            "workspace.list_dir",
            "workspace.glob",
            "workspace.search_text",
        ] {
            let tool = by_name.get(read_tool).expect("read tool registered");
            assert_eq!(tool.side_effect, ToolSideEffect::WorkspaceRead);
            assert!(!tool.requires_approval);
            assert_eq!(
                tool.target_payload_mode,
                ToolTargetPayloadMode::ExecutionRequest
            );
            assert_eq!(tool.target_protocol_id, WORKSPACE_TOOL_PROTOCOL);
        }

        for write_tool_name in [
            "workspace.write_file",
            "workspace.edit_file",
            "workspace.delete_file",
            "workspace.rename_path",
            "workspace.create_dir",
        ] {
            let write_tool = by_name.get(write_tool_name).expect("write tool registered");
            assert_eq!(write_tool.side_effect, ToolSideEffect::WorkspaceWrite);
            assert!(write_tool.requires_approval);
            assert_eq!(
                write_tool.target_payload_mode,
                ToolTargetPayloadMode::ExecutionRequest
            );
            assert_eq!(write_tool.target_protocol_id, WORKSPACE_TOOL_PROTOCOL);
        }
    }

    #[test]
    fn tools_plugin_executes_read_list_search_and_enforces_write_approval() {
        let root = tempdir().expect("workspace tempdir");
        fs::create_dir_all(root.path().join("src")).expect("create src");
        fs::create_dir_all(root.path().join("target")).expect("create target");
        fs::write(
            root.path().join("src/main.rs"),
            "fn main() {\n    println!(\"hello workspace\");\n}\n",
        )
        .expect("write main.rs");
        fs::write(root.path().join("README.md"), "# Workspace\nhello docs\n")
            .expect("write README.md");
        fs::write(root.path().join("target/ignored.txt"), "hello target\n")
            .expect("write target file");

        let config = WorkspacePluginConfig::new(root.path()).with_max_read_bytes(1024);
        let mut loaded = tools_plugin(config).build();
        assert_eq!(loaded.manifest.plugin_id.as_str(), PLUGIN_ID);
        let mut runner = loaded.runners.pop().expect("tools runner");

        // 1. workspace.list_dir
        let list_req = AgentToolExecuteRequest {
            call_id: Some("call-list".into()),
            name: "workspace.list_dir".into(),
            input: json!({ "path": "." }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let list_res = run_single_task(
            &mut runner,
            Task::new(
                "task-list",
                WORKSPACE_TOOL_PROTOCOL,
                serde_json::to_value(list_req).unwrap(),
            ),
        )
        .expect("list succeeds");
        let list_out = list_res.output.expect("list output");
        let entries = list_out["entries"].as_array().expect("entries array");
        assert_eq!(entries[0]["name"], "src");
        assert_eq!(entries[0]["kind"], "dir");
        assert!(entries.iter().any(|e| e["name"] == "README.md"));

        // 2. workspace.read_file
        let read_req = AgentToolExecuteRequest {
            call_id: Some("call-read".into()),
            name: "workspace.read_file".into(),
            input: json!({ "path": "src/main.rs", "max_bytes": 12 }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let read_res = run_single_task(
            &mut runner,
            Task::new(
                "task-read",
                WORKSPACE_TOOL_PROTOCOL,
                serde_json::to_value(read_req).unwrap(),
            ),
        )
        .expect("read succeeds");
        let read_out = read_res.output.expect("read output");
        assert_eq!(read_out["content"], "1 | fn main() {");
        assert_eq!(read_out["total_lines"], 3);
        assert_eq!(read_out["start_line"], 1);
        assert_eq!(read_out["end_line"], 1);
        assert_eq!(read_out["truncated"], true);

        // 3. workspace.search_text (ignores target/)
        let search_req = AgentToolExecuteRequest {
            call_id: Some("call-search".into()),
            name: "workspace.search_text".into(),
            input: json!({ "query": "hello" }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let search_res = run_single_task(
            &mut runner,
            Task::new(
                "task-search",
                WORKSPACE_TOOL_PROTOCOL,
                serde_json::to_value(search_req).unwrap(),
            ),
        )
        .expect("search succeeds");
        let search_out = search_res.output.expect("search output");
        let matches = search_out["matches"].as_array().expect("matches");
        assert_eq!(matches.len(), 2);
        assert!(matches.iter().all(|m| m["path"] != "target/ignored.txt"));

        // 4. workspace.write_file blocked without approval
        let unapproved_write = AgentToolExecuteRequest {
            call_id: Some("call-write-1".into()),
            name: "workspace.write_file".into(),
            input: json!({ "path": "notes/plan.md", "content": "unapproved" }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-write-1",
                WORKSPACE_TOOL_PROTOCOL,
                serde_json::to_value(unapproved_write).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.approval_required");
        assert!(!root.path().join("notes/plan.md").exists());

        // 5. workspace.write_file blocked when approval is rejected or mismatched
        let rejected_write = AgentToolExecuteRequest {
            call_id: Some("call-write-2".into()),
            name: "workspace.write_file".into(),
            input: json!({ "path": "notes/plan.md", "content": "rejected" }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_write(
                "sess-1",
                "turn-1",
                "call-write-2",
                1,
                PermissionDecisionKind::Rejected,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-write-2",
                WORKSPACE_TOOL_PROTOCOL,
                serde_json::to_value(rejected_write).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.permission.denied");
        assert!(!root.path().join("notes/plan.md").exists());

        // 6. workspace.write_file blocked in ReadOnly mode even with approval
        let readonly_write = AgentToolExecuteRequest {
            call_id: Some("call-write-3".into()),
            name: "workspace.write_file".into(),
            input: json!({ "path": "notes/plan.md", "content": "readonly" }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_write(
                "sess-1",
                "turn-1",
                "call-write-3",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::ReadOnly,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-write-3",
                WORKSPACE_TOOL_PROTOCOL,
                serde_json::to_value(readonly_write).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.permission.read_only");
        assert!(!root.path().join("notes/plan.md").exists());

        // 7. workspace.write_file succeeds atomically with valid approval
        let approved_write = AgentToolExecuteRequest {
            call_id: Some("call-write-4".into()),
            name: "workspace.write_file".into(),
            input: json!({ "path": "notes/plan.md", "content": "approved content\n" }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_write(
                "sess-1",
                "turn-1",
                "call-write-4",
                2,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let write_res = run_single_task(
            &mut runner,
            Task::new(
                "task-write-4",
                WORKSPACE_TOOL_PROTOCOL,
                serde_json::to_value(approved_write).unwrap(),
            ),
        )
        .expect("approved write succeeds");
        let write_out = write_res.output.expect("write output");
        assert_eq!(write_out["path"], "notes/plan.md");
        assert_eq!(write_out["created"], true);
        assert_eq!(
            fs::read_to_string(root.path().join("notes/plan.md")).unwrap(),
            "approved content\n"
        );
        // Ensure no temporary sibling files remain.
        let notes_entries: Vec<_> = fs::read_dir(root.path().join("notes"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(notes_entries, vec!["plan.md"]);
    }

    #[test]
    fn context_plugin_collects_deterministic_items_and_provenance() {
        let root = tempdir().expect("workspace tempdir");
        fs::create_dir_all(root.path().join("crates")).expect("create crates");
        fs::write(root.path().join("Cargo.toml"), "[workspace]\n").expect("write Cargo.toml");
        fs::write(
            root.path().join("AGENTS.md"),
            "# Rules\nAlways run cargo xtask verify.\n",
        )
        .expect("write AGENTS.md");

        let config = WorkspacePluginConfig::new(root.path())
            .with_max_agents_excerpt_bytes(24)
            .with_lilia_home(root.path().join(".test-lilia-home"));
        let mut loaded = context_plugin(config).build();
        let mut runner = loaded.runners.pop().expect("context runner");
        assert_eq!(runner.descriptor().runner_id.as_str(), CONTEXT_PROVIDER_ID);

        let request = ContextProviderRequest {
            session_id: "sess-1".into(),
            turn_id: "turn-1".into(),
            provider_id: CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };

        let first = run_single_task(
            &mut runner,
            Task::new(
                "ctx-1",
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                serde_json::to_value(&request).unwrap(),
            ),
        )
        .expect("context collect 1");
        let second = run_single_task(
            &mut runner,
            Task::new(
                "ctx-2",
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                serde_json::to_value(&request).unwrap(),
            ),
        )
        .expect("context collect 2");

        let result1: ContextProviderResult =
            serde_json::from_value(first.output.expect("output 1")).expect("decode result 1");
        let result2: ContextProviderResult =
            serde_json::from_value(second.output.expect("output 2")).expect("decode result 2");
        assert_eq!(result1, result2);
        assert_eq!(result1.provider_id, CONTEXT_PROVIDER_ID);
        assert_eq!(
            result1.placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Prefix
        );
        assert!(!result1.required);
        assert!(!result1.summary.contains("- crates/"));
        assert!(!result1.summary.contains("- Cargo.toml"));
        assert!(result1.summary.contains("AGENTS.md excerpt (truncated)"));

        let items: Vec<ContextItemRef> =
            serde_json::from_value(first.events[0].payload["items"].clone()).expect("decode items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item_id, "workspace:agents_md");
        assert_eq!(
            items[0].placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Prefix
        );
        assert_eq!(items[0].provenance.provider_id, CONTEXT_PROVIDER_ID);
        assert_eq!(items[0].provenance.source_kind, CONTEXT_SOURCE_PROVIDER);
        assert_eq!(items[0].provenance.source_id, "AGENTS.md");

        let mut tree_loaded = tree_context_plugin(WorkspacePluginConfig::new(root.path())).build();
        let mut tree_runner = tree_loaded.runners.pop().expect("tree context runner");
        assert_eq!(
            tree_runner.descriptor().runner_id.as_str(),
            TREE_CONTEXT_PROVIDER_ID
        );
        let tree_request = ContextProviderRequest {
            session_id: "sess-1".into(),
            turn_id: "turn-1".into(),
            provider_id: TREE_CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let tree_res = run_single_task(
            &mut tree_runner,
            Task::new(
                "ctx-tree-1",
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                serde_json::to_value(&tree_request).unwrap(),
            ),
        )
        .expect("tree collect");
        let tree_output: ContextProviderResult =
            serde_json::from_value(tree_res.output.expect("tree output")).expect("decode tree");
        assert_eq!(tree_output.provider_id, TREE_CONTEXT_PROVIDER_ID);
        assert_eq!(
            tree_output.placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Trailing
        );
        assert!(tree_output.summary.contains("- crates/"));
        assert!(tree_output.summary.contains("- Cargo.toml"));
        assert!(!tree_output.summary.contains("AGENTS.md excerpt"));
    }

    #[test]
    fn context_plugin_omits_agents_item_when_agents_md_missing() {
        let root = tempdir().expect("workspace tempdir");
        fs::write(root.path().join("README.md"), "hello\n").expect("write README");

        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let config = WorkspacePluginConfig::new(root.path())
            .with_lilia_home(root.path().join(".test-lilia-home"));
        let items = collect_context_items(&sandbox, &config, "7").expect("collect items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item_id, "workspace:tree");
        assert_eq!(
            items[0].placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Trailing
        );
        assert_eq!(items[0].provenance.source_version, "7");
    }

    #[test]
    fn read_file_line_pagination_reads_past_max_read_bytes() {
        let root = tempdir().expect("workspace tempdir");
        let mut lines = String::new();
        for idx in 1..=200 {
            lines.push_str(&format!("line-{idx:03}: 0123456789abcdef\n"));
        }
        fs::write(root.path().join("big.txt"), &lines).expect("write big file");

        let config = WorkspacePluginConfig::new(root.path()).with_max_read_bytes(256);
        let sandbox = WorkspaceSandbox::with_max_read_bytes(root.path(), 256).expect("sandbox");
        let req = AgentToolExecuteRequest {
            call_id: Some("call-page".into()),
            name: "workspace.read_file".into(),
            input: json!({
                "path": "big.txt",
                "start_line": 195,
                "end_line": 198
            }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let out = execute_tool_request(&sandbox, &config, &req).expect("paginated read succeeds");
        assert_eq!(out["start_line"], 195);
        assert_eq!(out["end_line"], 198);
        assert_eq!(out["lines_read"], 4);
        assert_eq!(out["truncated"], false);
        assert_eq!(out["has_more"], true);
        let content = out["content"].as_str().expect("content string");
        assert!(content.contains("line-195:"));
        assert!(content.contains("line-198:"));
        assert!(!content.contains("line-194:"));
    }

    #[test]
    fn glob_and_regex_search_respect_noise_dirs_and_gitignore() {
        let root = tempdir().expect("workspace tempdir");
        fs::create_dir_all(root.path().join("src/nested")).expect("create src");
        fs::create_dir_all(root.path().join("node_modules/pkg")).expect("create node_modules");
        fs::create_dir_all(root.path().join("dist")).expect("create dist");
        fs::write(root.path().join(".gitignore"), "*.log\nignored_dir/\n")
            .expect("write gitignore");
        fs::create_dir_all(root.path().join("ignored_dir")).expect("create ignored_dir");
        fs::write(root.path().join("src/lib.rs"), "pub fn alpha_123() {}\n").expect("write lib");
        fs::write(
            root.path().join("src/nested/mod.rs"),
            "pub fn beta_456() {}\n",
        )
        .expect("write mod");
        fs::write(root.path().join("app.log"), "alpha_999\n").expect("write log");
        fs::write(root.path().join("ignored_dir/x.rs"), "alpha_888\n").expect("write ignored");
        fs::write(root.path().join("node_modules/pkg/index.js"), "alpha_777\n")
            .expect("write node_modules");
        fs::write(root.path().join("dist/bundle.js"), "alpha_666\n").expect("write dist");

        let config = WorkspacePluginConfig::new(root.path());
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");

        let glob_req = AgentToolExecuteRequest {
            call_id: Some("call-glob".into()),
            name: "workspace.glob".into(),
            input: json!({ "pattern": "**/*.rs" }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let glob_out = execute_tool_request(&sandbox, &config, &glob_req).expect("glob succeeds");
        let glob_matches: Vec<&str> = glob_out["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(glob_matches, vec!["src/lib.rs", "src/nested/mod.rs"]);

        let search_req = AgentToolExecuteRequest {
            call_id: Some("call-regex".into()),
            name: "workspace.search_text".into(),
            input: json!({ "query": "(alpha|beta)_\\d+", "regex": true }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let search_out =
            execute_tool_request(&sandbox, &config, &search_req).expect("regex search succeeds");
        let search_matches = search_out["matches"].as_array().expect("matches");
        assert_eq!(search_matches.len(), 2);
        assert_eq!(search_matches[0]["path"], "src/lib.rs");
        assert_eq!(search_matches[1]["path"], "src/nested/mod.rs");
    }

    #[test]
    fn context_plugin_collects_claude_md_and_lilia_rules_with_12k_default() {
        let root = tempdir().expect("workspace tempdir");
        fs::create_dir_all(root.path().join(".lilia")).expect("create .lilia");
        fs::write(
            root.path().join("CLAUDE.md"),
            "# Claude Rules\nBe concise.\n",
        )
        .expect("write CLAUDE.md");
        fs::write(
            root.path().join(".lilia/rules.md"),
            "# Lilia Rules\nVerify builds.\n",
        )
        .expect("write rules.md");

        let config = WorkspacePluginConfig::new(root.path())
            .with_lilia_home(root.path().join(".test-lilia-home"));
        assert_eq!(config.max_agents_excerpt_bytes, 12 * 1024);
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let items = collect_context_items(&sandbox, &config, "1").expect("collect items");
        let ids: Vec<&str> = items.iter().map(|i| i.item_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "workspace:tree",
                "workspace:claude_md",
                "workspace:lilia_rules_md"
            ]
        );
    }

    #[test]
    fn user_claude_md_local_rules_and_imports_join_static_rules_in_precedence_order() {
        let root = tempdir().expect("workspace");
        let home = tempdir().expect("user home");
        let lilia_home = tempdir().expect("lilia home");
        fs::create_dir_all(home.path().join(".claude")).expect("user .claude");
        fs::create_dir_all(root.path().join("docs")).expect("docs");
        for (path, content) in [
            (
                home.path().join(".claude/CLAUDE.md"),
                "user-rule\n@style.md @~/notes.md",
            ),
            (home.path().join(".claude/style.md"), "user-style"),
            (home.path().join("notes.md"), "user-notes"),
            (lilia_home.path().join("rules.md"), "lilia-rule"),
            (root.path().join("AGENTS.md"), "agents-rule"),
            (
                root.path().join("CLAUDE.md"),
                "@AGENTS.md\nclaude-rule @docs/build.md",
            ),
            (root.path().join("CLAUDE.local.md"), "local-rule"),
            (root.path().join("docs/build.md"), "build-guide"),
        ] {
            fs::write(path, content).expect("write rule file");
        }
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let config = WorkspacePluginConfig::new(root.path())
            .with_lilia_home(lilia_home.path())
            .with_user_home(home.path());
        let items =
            collect_static_rules_context_items(&sandbox, &config, "1").expect("collect rules");
        let ids: Vec<&str> = items.iter().map(|item| item.item_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "workspace:user_claude_md",
                "workspace:global_rules_md",
                "workspace:agents_md",
                "workspace:claude_md",
                "workspace:claude_local_md",
            ]
        );
        for expected in ["user-rule", "user-style", "user-notes"] {
            assert!(items[0].summary.contains(expected), "missing {expected}");
        }
        assert_eq!(
            items[0].priority,
            mutsuki_agent_contracts::ContextPriority::Normal
        );
        assert!(items[3].summary.contains("build-guide"));
        assert!(!items[3].summary.contains("agents-rule"));

        let without_user = collect_static_rules_context_items(
            &sandbox,
            &WorkspacePluginConfig::new(root.path()).with_lilia_home(lilia_home.path()),
            "1",
        )
        .expect("collect without user home");
        assert_eq!(without_user.len(), items.len() - 1);
    }

    #[test]
    fn context_plugin_loads_global_dir_and_scoped_rules_and_keeps_prefix_stable_on_file_churn() {
        let root = tempdir().expect("workspace tempdir");
        let lilia_home = tempdir().expect("lilia_home tempdir");
        fs::write(
            lilia_home.path().join("rules.md"),
            "# Global Rules\nUse cargo --locked.\n",
        )
        .expect("write global rules");

        fs::create_dir_all(root.path().join(".claude/rules")).expect("create .claude/rules");
        fs::create_dir_all(root.path().join(".lilia/rules")).expect("create .lilia/rules");
        fs::create_dir_all(root.path().join("crates/sub")).expect("create crates/sub");
        fs::write(root.path().join("AGENTS.md"), "# Root Agents\nRoot rule.\n")
            .expect("write root AGENTS");
        fs::write(
            root.path().join(".claude/rules/style.md"),
            "# Style\nKeep functions small.\n",
        )
        .expect("write claude style rule");
        fs::write(
            root.path().join(".lilia/rules/safety.md"),
            "# Safety\nNo stubs.\n",
        )
        .expect("write lilia safety rule");
        fs::write(
            root.path().join("crates/sub/AGENTS.md"),
            "# Subcrate\nRun subcrate tests.\n",
        )
        .expect("write scoped AGENTS");
        fs::write(
            root.path().join("crates/sub/CLAUDE.md"),
            "# Subcrate Claude\nUse subcrate helpers.\n",
        )
        .expect("write scoped CLAUDE");

        let config = WorkspacePluginConfig::new(root.path()).with_lilia_home(lilia_home.path());
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let items = collect_context_items(&sandbox, &config, "1").expect("collect items");

        let tree_item = items
            .iter()
            .find(|i| i.item_id == "workspace:tree")
            .expect("tree item");
        assert_eq!(
            tree_item.placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Trailing
        );

        let expected_prefix_ids = [
            "workspace:global_rules_md",
            "workspace:agents_md",
            "workspace:claude_rules:.claude/rules/style.md",
            "workspace:lilia_rules:.lilia/rules/safety.md",
            "workspace:scoped_rules:crates/sub/AGENTS.md",
            "workspace:scoped_rules:crates/sub/CLAUDE.md",
        ];
        for id in expected_prefix_ids {
            let item = items
                .iter()
                .find(|i| i.item_id == id)
                .unwrap_or_else(|| panic!("missing rule item `{id}` in {items:?}"));
            assert_eq!(
                item.placement,
                mutsuki_agent_contracts::ContextInjectionPlacement::Prefix
            );
        }

        // Verify runner Prefix output stays byte-identical when top-level files are created/deleted.
        let mut loaded = context_plugin(config).build();
        let mut runner = loaded.runners.pop().expect("context runner");
        let req = ContextProviderRequest {
            session_id: "sess-kv".into(),
            turn_id: "turn-1".into(),
            provider_id: CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let res1: ContextProviderResult = serde_json::from_value(
            run_single_task(
                &mut runner,
                Task::new(
                    "ctx-kv-1",
                    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                    serde_json::to_value(&req).unwrap(),
                ),
            )
            .expect("run 1")
            .output
            .unwrap(),
        )
        .unwrap();

        fs::write(root.path().join("ephemeral_file.txt"), "new file\n").expect("create file");
        let res2: ContextProviderResult = serde_json::from_value(
            run_single_task(
                &mut runner,
                Task::new(
                    "ctx-kv-2",
                    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                    serde_json::to_value(&req).unwrap(),
                ),
            )
            .expect("run 2")
            .output
            .unwrap(),
        )
        .unwrap();

        // Verify `lilia.context.workspace` stays byte-identical on file churn (Prefix) while
        // `lilia.context.workspace_tree` carries the volatile tree in Trailing.
        assert_eq!(
            res1.placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Prefix
        );
        assert!(res1.summary.contains("Global Rule"));
        assert_eq!(res1.summary, res2.summary);
        assert!(!res2.summary.contains("ephemeral_file.txt"));

        let mut tree_loaded =
            tree_context_plugin(WorkspacePluginConfig::new(root.path())).build();
        let mut tree_runner = tree_loaded.runners.pop().expect("tree context runner");
        let tree_req = ContextProviderRequest {
            session_id: "sess-kv".into(),
            turn_id: "turn-2".into(),
            provider_id: TREE_CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let tree_res: ContextProviderResult = serde_json::from_value(
            run_single_task(
                &mut tree_runner,
                Task::new(
                    "ctx-kv-tree",
                    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                    serde_json::to_value(&tree_req).unwrap(),
                ),
            )
            .expect("tree run")
            .output
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            tree_res.placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Trailing
        );
        assert!(tree_res.summary.contains("ephemeral_file.txt"));
    }

    #[test]
    fn context_plugin_preserves_truncated_cjk_global_rules_without_dropping() {
        let root = tempdir().expect("workspace tempdir");
        fs::write(root.path().join("README.md"), "hello\n").expect("write README");
        let lilia_home = tempdir().expect("lilia home tempdir");
        // Write >16 KiB of 3-byte CJK characters so truncation lands mid-codepoint unless valid_up_to is used.
        let cjk_payload = "中文规则".repeat(2000);
        assert!(cjk_payload.len() > 16 * 1024);
        fs::write(lilia_home.path().join("rules.md"), &cjk_payload).expect("write cjk rules");

        let config = WorkspacePluginConfig::new(root.path()).with_lilia_home(lilia_home.path());
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let items = collect_context_items(&sandbox, &config, "1").expect("collect items");
        let global = items
            .iter()
            .find(|i| i.item_id == "workspace:global_rules_md")
            .expect("truncated CJK global rules.md must be preserved");
        assert!(global.summary.contains("中文规则"));
    }

    #[test]
    fn context_plugin_emits_trailing_when_only_workspace_tree_exists() {
        let root = tempdir().expect("workspace tempdir");
        fs::write(root.path().join("README.md"), "hello\n").expect("write README");
        let config = WorkspacePluginConfig::new(root.path())
            .with_lilia_home(root.path().join(".test-lilia-home"));
        let mut loaded = context_plugin(config.clone()).build();
        let mut runner = loaded.runners.pop().expect("context runner");
        let req = ContextProviderRequest {
            session_id: "sess-tree".into(),
            turn_id: "turn-1".into(),
            provider_id: CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let res: ContextProviderResult = serde_json::from_value(
            run_single_task(
                &mut runner,
                Task::new(
                    "ctx-tree-1",
                    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                    serde_json::to_value(&req).unwrap(),
                ),
            )
            .expect("run")
            .output
            .unwrap(),
        )
        .unwrap();
        assert!(
            res.summary.contains("Workspace root:"),
            "expected non-empty static workspace root fallback summary, got: {}",
            res.summary
        );

        let mut tree_loaded = tree_context_plugin(config).build();
        let mut tree_runner = tree_loaded.runners.pop().expect("tree context runner");
        let tree_req = ContextProviderRequest {
            session_id: "sess-tree".into(),
            turn_id: "turn-1".into(),
            provider_id: TREE_CONTEXT_PROVIDER_ID.into(),
            input: Value::Null,
            query: None,
        };
        let tree_res: ContextProviderResult = serde_json::from_value(
            run_single_task(
                &mut tree_runner,
                Task::new(
                    "ctx-tree-2",
                    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                    serde_json::to_value(&tree_req).unwrap(),
                ),
            )
            .expect("tree run")
            .output
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            tree_res.placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Trailing
        );
        assert!(tree_res.summary.contains("- README.md"));

        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let cfg = WorkspacePluginConfig::new(root.path())
            .with_lilia_home(root.path().join(".test-lilia-home"));
        let tree_only = collect_tree_context_item(&sandbox, &cfg, "1").expect("tree only");
        assert_eq!(tree_only.provenance.provider_id, TREE_CONTEXT_PROVIDER_ID);
        assert_eq!(
            tree_only.placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Trailing
        );
        let static_only =
            collect_static_rules_context_items(&sandbox, &cfg, "1").expect("static only");
        assert!(static_only.is_empty());
    }

    #[test]
    fn sandbox_jailed_create_dir_rename_and_delete_dir() {
        let root = tempdir().expect("workspace tempdir");
        let outside = tempdir().expect("outside tempdir");
        let outside_dir = outside.path().join("ext_dir");
        fs::create_dir_all(&outside_dir).expect("create outside dir");
        fs::write(outside_dir.join("keep.txt"), "do not touch").expect("write outside");

        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");

        // 1. create_dir happy path & idempotence
        let created = sandbox.create_dir("src/nested/mod").expect("create_dir");
        assert!(created.is_dir());
        assert_eq!(sandbox.relative_path(&created).unwrap(), "src/nested/mod");
        let created_again = sandbox
            .create_dir("src/nested/mod")
            .expect("create_dir idempotent");
        assert_eq!(created, created_again);

        // create_dir refuses root, traversal, out-of-root, and existing regular file
        assert!(matches!(
            sandbox.create_dir(".").unwrap_err(),
            WorkspaceError::InvalidPath { .. }
        ));
        assert!(matches!(
            sandbox.create_dir("../escape").unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));
        assert!(matches!(
            sandbox
                .create_dir(&outside.path().join("new_dir").to_string_lossy())
                .unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));
        fs::write(root.path().join("plain.txt"), "hello").expect("write plain");
        assert!(matches!(
            sandbox.create_dir("plain.txt").unwrap_err(),
            WorkspaceError::NotADirectory { .. }
        ));

        // 2. rename_path happy paths (file and directory, auto-creating destination parent)
        let renamed_file = sandbox
            .rename_path("plain.txt", "docs/renamed.txt")
            .expect("rename file");
        assert!(!root.path().join("plain.txt").exists());
        assert_eq!(fs::read_to_string(&renamed_file).unwrap(), "hello");
        assert_eq!(
            sandbox.relative_path(&renamed_file).unwrap(),
            "docs/renamed.txt"
        );

        let renamed_dir = sandbox
            .rename_path("src/nested", "src/moved")
            .expect("rename dir");
        assert!(!root.path().join("src/nested").exists());
        assert!(renamed_dir.join("mod").is_dir());

        // rename_path refuses root, traversal, out-of-root, missing source, and dir self-nesting
        assert!(matches!(
            sandbox.rename_path(".", "other").unwrap_err(),
            WorkspaceError::InvalidPath { .. }
        ));
        assert!(matches!(
            sandbox.rename_path("docs/renamed.txt", ".").unwrap_err(),
            WorkspaceError::InvalidPath { .. }
        ));
        assert!(matches!(
            sandbox
                .rename_path("docs/renamed.txt", "../escaped.txt")
                .unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));
        assert!(matches!(
            sandbox
                .rename_path(
                    &outside_dir.join("keep.txt").to_string_lossy(),
                    "stolen.txt"
                )
                .unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));
        assert!(matches!(
            sandbox
                .rename_path("does_not_exist.txt", "x.txt")
                .unwrap_err(),
            WorkspaceError::NotFound { .. }
        ));
        assert!(matches!(
            sandbox.rename_path("src", "src/inside_self").unwrap_err(),
            WorkspaceError::InvalidPath { .. }
        ));

        // 3. delete_dir non-recursive vs recursive
        assert!(sandbox.delete_dir("src", false).is_err());
        assert!(root.path().join("src").is_dir());

        sandbox
            .delete_dir("src/moved/mod", false)
            .expect("delete empty dir");
        assert!(!root.path().join("src/moved/mod").exists());

        fs::write(root.path().join("src/moved/child.txt"), "bye").expect("write child");
        sandbox.delete_dir("src", true).expect("delete recursive");
        assert!(!root.path().join("src").exists());

        // delete_dir refuses workspace root, files, traversal, out-of-root, and missing paths
        assert!(matches!(
            sandbox.delete_dir(".", true).unwrap_err(),
            WorkspaceError::InvalidPath { .. }
        ));
        assert!(matches!(
            sandbox
                .delete_dir(&root.path().to_string_lossy(), true)
                .unwrap_err(),
            WorkspaceError::InvalidPath { .. }
        ));
        assert!(matches!(
            sandbox.delete_dir("docs/renamed.txt", true).unwrap_err(),
            WorkspaceError::NotADirectory { .. }
        ));
        assert!(matches!(
            sandbox.delete_dir("../outside", true).unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));
        assert!(matches!(
            sandbox
                .delete_dir(&outside_dir.to_string_lossy(), true)
                .unwrap_err(),
            WorkspaceError::PathEscape { .. }
        ));
        assert!(matches!(
            sandbox.delete_dir("no_such_dir", true).unwrap_err(),
            WorkspaceError::NotFound { .. }
        ));

        // 4. Symlink escape guards (when host OS allows creating symlinks)
        let escape_link = root.path().join("escape_link");
        if try_create_symlink(&outside_dir, &escape_link, true) {
            assert!(matches!(
                sandbox.create_dir("escape_link/sub").unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert!(matches!(
                sandbox.rename_path("escape_link", "local_dir").unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert!(matches!(
                sandbox
                    .rename_path("docs/renamed.txt", "escape_link/moved.txt")
                    .unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert!(matches!(
                sandbox.delete_dir("escape_link", true).unwrap_err(),
                WorkspaceError::PathEscape { .. }
            ));
            assert!(outside_dir.join("keep.txt").exists());
        }
    }

    #[test]
    fn read_file_formats_line_numbers_supports_opt_out_and_handles_binary_files() {
        let root = tempdir().expect("workspace tempdir");
        fs::write(root.path().join("notes.txt"), "alpha\nbeta\ngamma\n").expect("write text");
        fs::write(root.path().join("raw.bin"), b"\x00\x01\x02binary").expect("write bin");
        fs::write(
            root.path().join("pic.png"),
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
        )
        .expect("write png");
        fs::write(root.path().join("doc.pdf"), b"%PDF-1.7\n%\x80\x81\n").expect("write pdf");

        let config = WorkspacePluginConfig::new(root.path());
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");

        let numbered = execute_tool_request(
            &sandbox,
            &config,
            &AgentToolExecuteRequest {
                call_id: Some("c1".into()),
                name: "workspace.read_file".into(),
                input: json!({ "path": "notes.txt" }),
                session_id: Some("s1".into()),
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("read numbered");
        assert_eq!(numbered["content"], "1 | alpha\n2 | beta\n3 | gamma");
        assert_eq!(numbered["total_lines"], 3);
        assert_eq!(numbered["start_line"], 1);
        assert_eq!(numbered["end_line"], 3);
        assert_eq!(numbered["is_binary"], false);

        let raw_text = execute_tool_request(
            &sandbox,
            &config,
            &AgentToolExecuteRequest {
                call_id: Some("c2".into()),
                name: "workspace.read_file".into(),
                input: json!({ "path": "notes.txt", "line_numbers": false }),
                session_id: Some("s1".into()),
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("read raw");
        assert_eq!(raw_text["content"], "alpha\nbeta\ngamma\n");
        assert_eq!(raw_text["total_lines"], 3);

        for (file, expected_kind, expected_mime) in [
            ("raw.bin", "binary", "application/octet-stream"),
            ("pic.png", "image", "image/png"),
            ("doc.pdf", "pdf", "application/pdf"),
        ] {
            let out = execute_tool_request(
                &sandbox,
                &config,
                &AgentToolExecuteRequest {
                    call_id: Some("c-bin".into()),
                    name: "workspace.read_file".into(),
                    input: json!({ "path": file }),
                    session_id: Some("s1".into()),
                    approval: None,
                    context: None,
                    permission_mode: AgentPermissionMode::Ask,
                },
            )
            .expect("binary metadata read succeeds");
            assert_eq!(out["is_binary"], true);
            assert_eq!(out["file_kind"], expected_kind);
            assert_eq!(out["mime_type"], expected_mime);
            assert_eq!(out["content"], "");
        }
    }

    #[test]
    fn write_tools_require_call_id_and_execute_edit_delete_rename_create_dir() {
        let root = tempdir().expect("workspace tempdir");
        fs::write(root.path().join("code.rs"), "fn a() { 1 }\nfn b() { 1 }\n").expect("write code");

        let config = WorkspacePluginConfig::new(root.path());
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");

        // Missing call_id is rejected even with matching approval action_id.
        let missing_call_id = AgentToolExecuteRequest {
            call_id: None,
            name: "workspace.write_file".into(),
            input: json!({ "path": "x.txt", "content": "nope" }),
            session_id: Some("s1".into()),
            approval: Some(approval_for_write(
                "s1",
                "t1",
                "call-x",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        assert_eq!(
            execute_tool_request(&sandbox, &config, &missing_call_id)
                .unwrap_err()
                .code,
            "agent.approval.invalid_binding"
        );

        // edit_file with line validation disambiguates duplicate `1`
        let edit_req = AgentToolExecuteRequest {
            call_id: Some("call-edit".into()),
            name: "workspace.edit_file".into(),
            input: json!({
                "path": "code.rs",
                "old_text": "1",
                "new_text": "2",
                "start_line": 2,
                "end_line": 2
            }),
            session_id: Some("s1".into()),
            approval: Some(approval_for_tool(
                "s1",
                "t1",
                "call-edit",
                "workspace.edit_file",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let edit_out = execute_tool_request(&sandbox, &config, &edit_req).expect("edit succeeds");
        assert_eq!(edit_out["replacements"], 1);
        assert_eq!(
            fs::read_to_string(root.path().join("code.rs")).unwrap(),
            "fn a() { 1 }\nfn b() { 2 }\n"
        );

        // create_dir, rename_path, delete_file
        let mkdir_out = execute_tool_request(
            &sandbox,
            &config,
            &AgentToolExecuteRequest {
                call_id: Some("call-mkdir".into()),
                name: "workspace.create_dir".into(),
                input: json!({ "path": "moved" }),
                session_id: Some("s1".into()),
                approval: Some(approval_for_tool(
                    "s1",
                    "t1",
                    "call-mkdir",
                    "workspace.create_dir",
                    1,
                    PermissionDecisionKind::Approved,
                )),
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("create_dir succeeds");
        assert_eq!(mkdir_out["path"], "moved");
        assert_eq!(mkdir_out["created"], true);

        let rename_out = execute_tool_request(
            &sandbox,
            &config,
            &AgentToolExecuteRequest {
                call_id: Some("call-mv".into()),
                name: "workspace.rename_path".into(),
                input: json!({ "from": "code.rs", "to": "moved/code.rs" }),
                session_id: Some("s1".into()),
                approval: Some(approval_for_tool(
                    "s1",
                    "t1",
                    "call-mv",
                    "workspace.rename_path",
                    1,
                    PermissionDecisionKind::Approved,
                )),
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("rename succeeds");
        assert_eq!(rename_out["to"], "moved/code.rs");

        let del_out = execute_tool_request(
            &sandbox,
            &config,
            &AgentToolExecuteRequest {
                call_id: Some("call-rm".into()),
                name: "workspace.delete_file".into(),
                input: json!({ "path": "moved/code.rs" }),
                session_id: Some("s1".into()),
                approval: Some(approval_for_tool(
                    "s1",
                    "t1",
                    "call-rm",
                    "workspace.delete_file",
                    1,
                    PermissionDecisionKind::Approved,
                )),
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("delete succeeds");
        assert_eq!(del_out["deleted"], true);
        assert!(!root.path().join("moved/code.rs").exists());
    }

    #[test]
    fn search_text_supports_context_lines_file_glob_and_reports_skipped_oversized_files() {
        let root = tempdir().expect("workspace tempdir");
        fs::write(root.path().join("a.rs"), "line 1\nline 2 target\nline 3\n").expect("write a.rs");
        fs::write(root.path().join("b.txt"), "target in txt\n").expect("write b.txt");
        let big = "target ".repeat(100 * 1024); // ~700 KiB > 512 KiB
        fs::write(root.path().join("huge.rs"), big).expect("write huge.rs");

        let config = WorkspacePluginConfig::new(root.path());
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let out = execute_tool_request(
            &sandbox,
            &config,
            &AgentToolExecuteRequest {
                call_id: Some("call-search".into()),
                name: "workspace.search_text".into(),
                input: json!({
                    "query": "target",
                    "context_lines": 1,
                    "file_glob": "*.rs"
                }),
                session_id: Some("s1".into()),
                approval: None,
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            },
        )
        .expect("search succeeds");

        let matches = out["matches"].as_array().expect("matches");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["path"], "a.rs");
        assert_eq!(matches[0]["before_context"][0]["line"], 1);
        assert_eq!(matches[0]["before_context"][0]["text"], "line 1");
        assert_eq!(matches[0]["after_context"][0]["line"], 3);
        assert_eq!(matches[0]["after_context"][0]["text"], "line 3");

        let skipped = out["skipped_files"].as_array().expect("skipped_files");
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0]["path"], "huge.rs");
    }
}
