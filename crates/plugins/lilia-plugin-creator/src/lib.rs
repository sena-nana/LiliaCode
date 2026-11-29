pub mod introspect;
pub mod manifest;
pub mod reload;
pub mod scaffold;
pub mod tools;
pub mod validate;

use std::path::PathBuf;

use lilia_plugin_workspace::WorkspaceError;
use mutsuki_agent_services::ToolRegistry;
use mutsuki_runtime_host::{PluginScopeManager, ScopeId};
use thiserror::Error;

pub use introspect::{
    RuntimeIntrospection, RuntimeScopeSummary, inspect_runtime, list_user_plugins,
};
pub use manifest::{
    MANIFEST_FILE_NAME, MAX_PLUGIN_ID_LEN, MIN_PLUGIN_ID_LEN, UserPluginManifest,
    UserPluginSummary, validate_plugin_id,
};
pub use reload::{PluginReloadReceipt, reload_user_plugin};
pub use scaffold::{ScaffoldPluginRequest, ScaffoldPluginResult, scaffold_user_plugin};
pub use tools::{
    CONTEXT_PLUGIN_ID, CONTEXT_PROVIDER_ID, CREATOR_TOOL_PROTOCOL, CreatorContextRunner,
    CreatorToolProtocol, CreatorToolRunner, PLUGIN_ID, TOOLS_RUNNER_ID, collect_context_items,
    context_plugin, execute_tool_request, tool_descriptors, tools_plugin,
};
pub use validate::{PluginValidationReport, validate_user_plugin};

/// Structured errors produced by user plugin scaffolding, validation, introspection, and reload.
#[derive(Debug, Error)]
pub enum CreatorError {
    #[error("invalid plugin id `{plugin_id}`: {reason}")]
    InvalidPluginId { plugin_id: String, reason: String },
    #[error("plugins root `{path}` is invalid: {source}")]
    InvalidRoot {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("path `{path}` escapes plugins root")]
    PathEscape { path: String },
    #[error("user plugin `{plugin_id}` already exists at `{path}`")]
    AlreadyExists { plugin_id: String, path: PathBuf },
    #[error("validation failed for plugin `{plugin_id}`: {}", errors.join("; "))]
    ValidationFailed {
        plugin_id: String,
        errors: Vec<String>,
    },
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("mutsuki runtime scope error: {0}")]
    Runtime(String),
    #[error("creator I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("workspace containment error: {0}")]
    Workspace(#[from] WorkspaceError),
}

impl CreatorError {
    /// Returns a stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPluginId { .. } => "creator.invalid_plugin_id",
            Self::InvalidRoot { .. } => "creator.invalid_root",
            Self::PathEscape { .. } => "creator.path_escape",
            Self::AlreadyExists { .. } => "creator.already_exists",
            Self::ValidationFailed { .. } => "creator.validation_failed",
            Self::InvalidInput(_) => "agent.invalid_input",
            Self::Runtime(_) => "creator.runtime",
            Self::Io(_) => "creator.io",
            Self::Serialization(_) => "creator.serialization",
            Self::Workspace(err) => err.code(),
        }
    }
}

/// Configuration for LiliaCode creator tools and context provider plugins.
#[derive(Clone)]
pub struct CreatorPluginConfig {
    pub plugins_root: PathBuf,
    pub active_mode: String,
    pub scope_manager: PluginScopeManager,
    pub root_scope: ScopeId,
    pub tools: ToolRegistry,
    pub mounted_context_providers: Vec<String>,
}

impl CreatorPluginConfig {
    /// Creates a creator plugin configuration bound to a live Mutsuki runtime scope manager.
    pub fn new(
        plugins_root: impl Into<PathBuf>,
        active_mode: impl Into<String>,
        scope_manager: PluginScopeManager,
        root_scope: ScopeId,
        tools: ToolRegistry,
        mounted_context_providers: Vec<String>,
    ) -> Self {
        Self {
            plugins_root: plugins_root.into(),
            active_mode: active_mode.into(),
            scope_manager,
            root_scope,
            tools,
            mounted_context_providers,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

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
    use mutsuki_runtime_host::PluginLifetime;
    use serde_json::{Value, json};
    use tempfile::tempdir;

    use super::*;

    fn test_runtime_config(plugins_root: &std::path::Path) -> CreatorPluginConfig {
        let scope_manager = PluginScopeManager::new();
        let root_scope = scope_manager
            .scope_builder("lilia.harness.root", 1, PluginLifetime::Application)
            .activate_blocking(Duration::from_secs(5))
            .expect("activate root scope");
        let tools = ToolRegistry::default();
        for descriptor in tool_descriptors() {
            tools.register(descriptor).expect("register creator tool");
        }
        CreatorPluginConfig::new(
            plugins_root,
            "creator",
            scope_manager,
            root_scope,
            tools,
            vec![CONTEXT_PROVIDER_ID.to_owned()],
        )
    }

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

    fn approval_for_creator_tool(
        tool: &str,
        session_id: &str,
        turn_id: &str,
        call_id: &str,
        decision: PermissionDecisionKind,
    ) -> AgentToolApproval {
        AgentToolApproval {
            request: PermissionRequest {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: call_id.to_owned(),
                tool: tool.to_owned(),
                side_effect: ToolSideEffect::WorkspaceWrite,
                summary: format!("Approve {tool}"),
                version: 1,
            },
            decision: PermissionDecision {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: call_id.to_owned(),
                version: 1,
                decision,
            },
        }
    }

    #[test]
    fn validate_plugin_id_enforces_strict_containment_rules() {
        assert!(validate_plugin_id("my-plugin_1").is_ok());
        assert!(validate_plugin_id("ab").is_ok());
        assert!(validate_plugin_id("a").is_err());
        assert!(validate_plugin_id(&"a".repeat(49)).is_err());
        assert!(validate_plugin_id("Upper").is_err());
        assert!(validate_plugin_id("../evil").is_err());
        assert!(validate_plugin_id("foo/bar").is_err());
        assert!(validate_plugin_id("foo\\bar").is_err());
        assert!(validate_plugin_id("foo..bar").is_err());
    }

    #[test]
    fn scaffold_validate_and_reload_bumps_generation_and_disposes_previous_scope() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let cfg = test_runtime_config(&plugins_root);

        let request = ScaffoldPluginRequest::new(
            "hello-plugin",
            "Hello Plugin",
            "Minimal user plugin for testing",
        )
        .with_tool_name("hello.echo");
        let scaffolded = scaffold_user_plugin(&plugins_root, &request).expect("scaffold succeeds");
        assert_eq!(scaffolded.plugin_id, "hello-plugin");
        assert_eq!(
            scaffolded.files_created,
            vec!["manifest.json", "Cargo.toml", "src/lib.rs"]
        );
        assert!(scaffolded.manifest.protocol_id.ends_with("@1"));

        // Reject overwrite on existing plugin directory.
        let dup_err = scaffold_user_plugin(&plugins_root, &request)
            .expect_err("overwriting existing plugin must fail");
        assert_eq!(dup_err.code(), "creator.already_exists");

        let report =
            validate_user_plugin(&plugins_root, "hello-plugin").expect("validate succeeds");
        assert!(report.valid, "unexpected errors: {:?}", report.errors);

        // First reload activates generation 1.
        let receipt_1 = reload_user_plugin(
            &cfg.scope_manager,
            &cfg.root_scope,
            &plugins_root,
            "hello-plugin",
        )
        .expect("reload gen 1");
        assert_eq!(receipt_1.generation, 1);
        assert!(!receipt_1.previous_scope_disposed);

        // Second reload activates generation 2 and disposes generation 1.
        let receipt_2 = reload_user_plugin(
            &cfg.scope_manager,
            &cfg.root_scope,
            &plugins_root,
            "hello-plugin",
        )
        .expect("reload gen 2");
        assert_eq!(receipt_2.generation, 2);
        assert!(receipt_2.previous_scope_disposed);
        assert_ne!(receipt_1.scope_id, receipt_2.scope_id);

        let snapshots = cfg.scope_manager.snapshots();
        assert!(
            !snapshots
                .iter()
                .any(|snap| snap.scope_id.as_str() == receipt_1.scope_id),
            "disposed gen 1 scope must be retired from active snapshots"
        );
        let gen1_disposed_event = cfg.scope_manager.events_after(0).into_iter().any(|event| {
            event.scope_id.as_str() == receipt_1.scope_id
                && matches!(
                    event.kind,
                    mutsuki_runtime_host::ScopeEventKind::StateChanged {
                        to: mutsuki_runtime_host::ScopeState::Disposed,
                        ..
                    }
                )
        });
        assert!(
            gen1_disposed_event,
            "scope manager must record Disposed transition for gen 1"
        );
        let gen2 = snapshots
            .iter()
            .find(|snap| snap.scope_id.as_str() == receipt_2.scope_id)
            .expect("gen 2 snapshot present");
        assert_eq!(gen2.plugin_generation, 2);
        assert_eq!(gen2.state, mutsuki_runtime_host::ScopeState::Active);

        let inspected = inspect_runtime(
            &cfg.active_mode,
            &cfg.scope_manager,
            &cfg.tools,
            &cfg.mounted_context_providers,
            &plugins_root,
        )
        .expect("inspect runtime");
        assert_eq!(inspected.active_mode, "creator");
        assert_eq!(inspected.user_plugins.len(), 1);
        assert!(inspected.user_plugins[0].valid);
        assert!(
            inspected
                .registered_tools
                .contains(&"creator.reload_plan".to_owned())
        );
    }

    #[test]
    fn invalid_plugin_fails_reload_with_zero_leaked_scopes() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let cfg = test_runtime_config(&plugins_root);

        let bad_dir = plugins_root.join("bad-plugin");
        fs::create_dir_all(bad_dir.join("src")).expect("create bad dir");
        fs::write(
            bad_dir.join("manifest.json"),
            r#"{"plugin_id":"bad-plugin","name":"Bad","version":"0.1.0","description":"bad","protocol_id":"bad/v2","tools":["bad.run"],"context_providers":[]}"#,
        )
        .expect("write manifest");
        fs::write(
            bad_dir.join("Cargo.toml"),
            "[package]\nname = \"bad-plugin\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ntauri = \"2.0\"\n",
        )
        .expect("write Cargo.toml");
        fs::write(bad_dir.join("src/lib.rs"), "pub fn bad() {}\n").expect("write lib.rs");
        fs::write(bad_dir.join("index.ts"), "export const nope = 1;\n").expect("write ts");

        let before_count = cfg.scope_manager.snapshots().len();
        let err = reload_user_plugin(
            &cfg.scope_manager,
            &cfg.root_scope,
            &plugins_root,
            "bad-plugin",
        )
        .expect_err("invalid plugin must fail reload");
        assert_eq!(err.code(), "creator.validation_failed");
        assert_eq!(
            cfg.scope_manager.snapshots().len(),
            before_count,
            "no scope may leak on validation failure"
        );
    }

    #[test]
    fn validator_rejects_acl_and_unsafe_patterns() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");

        let req = ScaffoldPluginRequest::new("sec-check", "Sec Check", "Security pattern test");
        scaffold_user_plugin(&plugins_root, &req).expect("scaffold base");

        let lib_rs = plugins_root.join("sec-check/src/lib.rs");
        let original = fs::read_to_string(&lib_rs).expect("read lib.rs");

        for bad_snippet in [
            "\npub fn bad() { let _ = \"icacls\"; }\n",
            "\npub fn bad() { let _ = \"Set-Acl\"; }\n",
            "\npub fn bad() { let _ = \"SetNamedSecurityInfoW\"; }\n",
            "\npub fn bad() { let _ = \"CreateRestrictedToken\"; }\n",
            "\npub fn bad() { unsafe { } }\n",
        ] {
            fs::write(&lib_rs, format!("{original}{bad_snippet}")).expect("overwrite lib.rs");
            let report =
                validate_user_plugin(&plugins_root, "sec-check").expect("validate returns report");
            assert!(
                !report.valid,
                "expected invalid report for snippet: {bad_snippet}"
            );
            assert!(
                report
                    .errors
                    .iter()
                    .any(|err| err.contains("forbidden") || err.contains("unsafe")),
                "expected security error, got: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn tools_enforce_approval_and_binding_and_context_provider_collects_summary() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        fs::create_dir_all(&plugins_root).expect("create plugins root");
        let cfg = test_runtime_config(&plugins_root);

        for descriptor in tool_descriptors() {
            assert_eq!(
                descriptor.target_payload_mode,
                ToolTargetPayloadMode::ExecutionRequest
            );
            match descriptor.name.as_str() {
                "creator.inspect_runtime" => {
                    assert_eq!(descriptor.side_effect, ToolSideEffect::None);
                    assert!(!descriptor.requires_approval);
                }
                "creator.validate_plugin" => {
                    assert_eq!(descriptor.side_effect, ToolSideEffect::WorkspaceRead);
                    assert!(!descriptor.requires_approval);
                }
                "creator.scaffold_plugin" | "creator.reload_plan" => {
                    assert_eq!(descriptor.side_effect, ToolSideEffect::WorkspaceWrite);
                    assert!(descriptor.requires_approval);
                }
                other => panic!("unexpected tool `{other}`"),
            }
        }

        let mut tool_runner = tools_plugin(cfg.clone())
            .build()
            .runners
            .into_iter()
            .next()
            .expect("creator tool runner");

        // Unapproved scaffold must be rejected.
        let unapproved_scaffold = AgentToolExecuteRequest {
            call_id: Some("call-1".into()),
            name: "creator.scaffold_plugin".into(),
            input: json!({
                "plugin_id": "runner-plugin",
                "name": "Runner Plugin",
                "description": "Created via runner"
            }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut tool_runner,
            Task::new(
                "task-unapproved",
                CREATOR_TOOL_PROTOCOL,
                serde_json::to_value(unapproved_scaffold).expect("json"),
            ),
        )
        .expect_err("unapproved scaffold must fail");
        assert!(err.to_string().contains("agent.approval_required"));

        // Mismatched call_id binding must also be rejected.
        let mismatched_scaffold = AgentToolExecuteRequest {
            call_id: Some("call-other".into()),
            name: "creator.scaffold_plugin".into(),
            input: json!({
                "plugin_id": "runner-plugin",
                "name": "Runner Plugin",
                "description": "Created via runner"
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_creator_tool(
                "creator.scaffold_plugin",
                "sess-1",
                "turn-1",
                "call-1",
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut tool_runner,
            Task::new(
                "task-mismatch",
                CREATOR_TOOL_PROTOCOL,
                serde_json::to_value(mismatched_scaffold).expect("json"),
            ),
        )
        .expect_err("mismatched call_id must fail");
        assert!(err.to_string().contains("agent.approval.invalid_binding"));

        // Approved scaffold succeeds.
        let approved_scaffold = AgentToolExecuteRequest {
            call_id: Some("call-2".into()),
            name: "creator.scaffold_plugin".into(),
            input: json!({
                "plugin_id": "runner-plugin",
                "name": "Runner Plugin",
                "description": "Created via runner"
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_creator_tool(
                "creator.scaffold_plugin",
                "sess-1",
                "turn-1",
                "call-2",
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let scaffold_res = run_single_task(
            &mut tool_runner,
            Task::new(
                "task-scaffold",
                CREATOR_TOOL_PROTOCOL,
                serde_json::to_value(approved_scaffold).expect("json"),
            ),
        )
        .expect("approved scaffold succeeds");
        let scaffold_out: ScaffoldPluginResult =
            serde_json::from_value(scaffold_res.output.expect("output")).expect("decode scaffold");
        assert_eq!(scaffold_out.plugin_id, "runner-plugin");

        // Unapproved reload_plan must fail.
        let unapproved_reload = AgentToolExecuteRequest {
            call_id: Some("call-3".into()),
            name: "creator.reload_plan".into(),
            input: json!({ "plugin_id": "runner-plugin" }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut tool_runner,
            Task::new(
                "task-reload-unapproved",
                CREATOR_TOOL_PROTOCOL,
                serde_json::to_value(unapproved_reload).expect("json"),
            ),
        )
        .expect_err("unapproved reload must fail");
        assert!(err.to_string().contains("agent.approval_required"));

        // Approved reload_plan activates generation 1.
        let approved_reload = AgentToolExecuteRequest {
            call_id: Some("call-4".into()),
            name: "creator.reload_plan".into(),
            input: json!({ "plugin_id": "runner-plugin" }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_creator_tool(
                "creator.reload_plan",
                "sess-1",
                "turn-1",
                "call-4",
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let reload_res = run_single_task(
            &mut tool_runner,
            Task::new(
                "task-reload",
                CREATOR_TOOL_PROTOCOL,
                serde_json::to_value(approved_reload).expect("json"),
            ),
        )
        .expect("approved reload succeeds");
        let receipt: PluginReloadReceipt =
            serde_json::from_value(reload_res.output.expect("output")).expect("decode receipt");
        assert_eq!(receipt.generation, 1);

        // Context provider collects deterministic non-empty summary of scopes and user plugins.
        let mut ctx_runner = context_plugin(cfg)
            .build()
            .runners
            .into_iter()
            .next()
            .expect("creator context runner");
        let ctx_req = ContextProviderRequest {
            session_id: "sess-1".into(),
            turn_id: "turn-1".into(),
            provider_id: CONTEXT_PROVIDER_ID.to_owned(),
            input: Value::Null,
        };
        let ctx_res = run_single_task(
            &mut ctx_runner,
            Task::new(
                "task-ctx",
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL,
                serde_json::to_value(ctx_req).expect("json"),
            ),
        )
        .expect("context collection succeeds");
        let provider_res: ContextProviderResult =
            serde_json::from_value(ctx_res.output.expect("ctx output"))
                .expect("decode ContextProviderResult");
        assert_eq!(provider_res.provider_id, CONTEXT_PROVIDER_ID);
        assert!(provider_res.summary.contains("lilia.harness.root"));
        assert!(provider_res.summary.contains("runner-plugin"));

        let items_event = ctx_res
            .events
            .iter()
            .find(|ev| ev.kind == "lilia.context.plugins.items")
            .expect("items event");
        let items: Vec<ContextItemRef> =
            serde_json::from_value(items_event.payload.get("items").cloned().expect("items"))
                .expect("decode items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].provenance.source_kind, CONTEXT_SOURCE_PROVIDER);
    }
}
