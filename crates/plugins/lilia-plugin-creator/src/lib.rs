pub mod interface;
mod introspect;
pub mod manifest;
pub mod process_runtime;
pub mod reload;
pub mod scaffold;
pub mod tools;
pub mod validate;

use std::path::PathBuf;
use std::sync::Arc;

use lilia_plugin_workspace::WorkspaceError;
use lilia_storage::PluginRecord;
use mutsuki_agent_services::ToolRegistry;
use mutsuki_runtime_host::{PluginScopeManager, ScopeId};
use thiserror::Error;

pub use interface::{
    ActiveInterface, PluginInterface, active_interfaces, choose_plugin_interface, plugin_interfaces,
};
pub use introspect::{
    RuntimeIntrospection, RuntimeScopeSummary, inspect_runtime, list_user_plugins,
};
pub use manifest::{
    DEFAULT_PLUGIN_RPC_TIMEOUT_MS, MANIFEST_FILE_NAME, MAX_PLUGIN_ID_LEN, MIN_PLUGIN_ID_LEN,
    PluginContents, PluginTool, UserPluginEntrypoint, UserPluginKind, UserPluginManifest,
    UserPluginSummary, UserPluginToolSpec, is_named_after, read_plugin_manifest,
    validate_plugin_id,
};
pub use process_runtime::{
    CreatorPluginRunner, CreatorPluginRuntime, LoadedPluginSnapshot, ProcessConformanceReport,
    ProcessHandshakeResult, ProcessPluginClient, USER_PLUGIN_RUNNER_ID, USER_PLUGIN_TOOL_PROTOCOL,
    USER_PLUGINS_HOST_PLUGIN_ID, UserPluginContextRunner, UserPluginToolProtocol,
    descriptor_for_user_tool, run_process_conformance_check, user_plugins_plugin,
    user_plugins_plugin_with_context_providers,
};
pub use reload::{
    PluginDeleteReceipt, PluginReloadReceipt, PluginUnloadReceipt, ReloadOptions,
    allow_user_plugin, create_user_plugin, delete_user_plugin, disable_user_plugin,
    enable_user_plugin, reload_user_plugin_live, sync_tool_registry_allowlist,
    sync_tool_registry_allowlist_with_extra, unload_user_plugin,
};
pub use scaffold::{ScaffoldPluginRequest, ScaffoldPluginResult, scaffold_user_plugin};
pub use tools::{
    CONTEXT_PLUGIN_ID, CONTEXT_PROVIDER_ID, CREATOR_TOOL_PROTOCOL, CreatorContextRunner,
    CreatorToolProtocol, CreatorToolRunner, PLUGIN_ID, TOOLS_RUNNER_ID, collect_context_items,
    context_plugin, execute_tool_request, tool_descriptors, tools_plugin,
};
pub use validate::{
    PluginValidationReport, ValidationOptions, validate_user_plugin,
    validate_user_plugin_with_options,
};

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
        /// The errors in words for the user.
        shown: Vec<String>,
    },
    #[error("invalid input: {told}")]
    InvalidInput {
        told: String,
        /// The same in words for the user.
        shown: &'static str,
    },
    #[error("mutsuki runtime scope error: {0}")]
    Runtime(String),
    #[error("{0}")]
    NotStarted(String),
    #[error("{0}")]
    TimedOut(String),
    #[error("{0}")]
    Exited(String),
    #[error("the user stopped plugin `{plugin_id}`, so only the user can start it again")]
    Disabled { plugin_id: String },
    #[error(
        "the user has not allowed plugin `{plugin_id}` to run `{command}`, which only the user can do, in the settings"
    )]
    NotAllowed { plugin_id: String, command: String },
    /// The request never reached the plugin, so it can be made again.
    #[error("user plugin is not running: {0}")]
    NotSent(String),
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
            Self::InvalidInput { .. } => "agent.invalid_input",
            Self::Runtime(_)
            | Self::NotStarted(_)
            | Self::TimedOut(_)
            | Self::Exited(_)
            | Self::NotSent(_) => "creator.runtime",
            Self::Disabled { .. } => "creator.disabled",
            Self::NotAllowed { .. } => "creator.not_allowed",
            Self::Io(_) => "creator.io",
            Self::Serialization(_) => "creator.serialization",
            Self::Workspace(err) => err.code(),
        }
    }

    pub(crate) fn invalid_input(told: impl Into<String>, shown: &'static str) -> Self {
        Self::InvalidInput {
            told: told.into(),
            shown,
        }
    }

    /// The error in words for the user, while its other text is for the agent.
    pub fn shown(&self) -> String {
        match self {
            Self::InvalidPluginId { .. } => format!(
                "编号只能用小写英文字母、数字、“-”和“_”，长度为 {MIN_PLUGIN_ID_LEN} 到 {MAX_PLUGIN_ID_LEN}"
            ),
            Self::InvalidRoot { .. } => "无法打开扩展目录".to_owned(),
            Self::PathEscape { .. } => "扩展的目录指向别处".to_owned(),
            Self::AlreadyExists { plugin_id, .. } => format!("扩展 `{plugin_id}` 已经存在"),
            Self::ValidationFailed { shown, .. } => shown.join("；"),
            Self::InvalidInput { shown, .. } => (*shown).to_owned(),
            Self::Runtime(_) => "扩展没有正常运行，请再试一次".to_owned(),
            Self::NotStarted(_) => "无法启动扩展的程序，请检查启动命令".to_owned(),
            Self::TimedOut(_) => "扩展的程序没有按时回应".to_owned(),
            Self::Exited(_) => "扩展的程序意外退出".to_owned(),
            Self::NotSent(_) => "扩展的程序没有在运行".to_owned(),
            Self::Disabled { plugin_id } => format!("扩展 `{plugin_id}` 已停用，请先启用"),
            Self::NotAllowed { plugin_id, .. } => {
                format!("扩展 `{plugin_id}` 需要你允许后才能运行")
            }
            Self::Io(_) => "无法读写扩展的文件".to_owned(),
            Self::Serialization(_) => "扩展的内容格式不正确".to_owned(),
            Self::Workspace(_) => "无法读取扩展的文件".to_owned(),
        }
    }
}

/// Resolver returning the current active harness mode name (e.g. `"standard"`, `"creator"`).
pub type ActiveModeResolver = Arc<dyn Fn() -> String + Send + Sync>;

/// Configuration for LiliaCode creator tools and context provider plugins.
#[derive(Clone)]
pub struct CreatorPluginConfig {
    pub plugins_root: PathBuf,
    pub active_mode: String,
    pub active_mode_resolver: Option<ActiveModeResolver>,
    pub scope_manager: PluginScopeManager,
    pub root_scope: ScopeId,
    pub tools: ToolRegistry,
    pub mounted_context_providers: Vec<String>,
    pub record: PluginRecord,
    pub runtime: Arc<CreatorPluginRuntime>,
    pub on_live_reload: Option<Arc<dyn Fn() + Send + Sync>>,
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
        record: PluginRecord,
    ) -> Self {
        Self {
            plugins_root: plugins_root.into(),
            active_mode: active_mode.into(),
            active_mode_resolver: None,
            scope_manager,
            root_scope,
            tools,
            mounted_context_providers,
            record,
            runtime: Arc::new(CreatorPluginRuntime::new()),
            on_live_reload: None,
        }
    }

    pub fn with_runtime(mut self, runtime: Arc<CreatorPluginRuntime>) -> Self {
        self.runtime = runtime;
        self
    }

    pub fn with_on_live_reload(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.on_live_reload = Some(hook);
        self
    }

    pub fn with_active_mode_resolver(mut self, resolver: ActiveModeResolver) -> Self {
        self.active_mode_resolver = Some(resolver);
        self
    }

    pub fn current_active_mode(&self) -> String {
        self.active_mode_resolver
            .as_ref()
            .map(|resolver| resolver())
            .unwrap_or_else(|| self.active_mode.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use lilia_storage::{HomeWriter, LiliaDataPaths, WriterRole};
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

    /// Reloads the plugin after the user allowed it as it is now.
    fn allow_and_reload(
        config: &CreatorPluginConfig,
        plugin_id: &str,
        options: &ReloadOptions,
    ) -> Result<PluginReloadReceipt, CreatorError> {
        let manifest = read_plugin_manifest(&config.plugins_root, plugin_id)?;
        config.record.allow(&manifest.start())?;
        reload_user_plugin_live(config, plugin_id, options)
    }

    /// Validates the plugin after the user allowed it as it is now.
    fn allow_and_validate(
        record: &PluginRecord,
        plugins_root: &std::path::Path,
        plugin_id: &str,
        options: &ValidationOptions,
    ) -> Result<PluginValidationReport, CreatorError> {
        let manifest = read_plugin_manifest(plugins_root, plugin_id)?;
        record.allow(&manifest.start())?;
        validate_user_plugin_with_options(plugins_root, plugin_id, options, record)
    }

    fn record_beside(plugins_root: &std::path::Path) -> PluginRecord {
        let home = plugins_root.parent().expect("a home directory");
        let paths = LiliaDataPaths::from_home(home);
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).expect("own the home");
        PluginRecord::new(&writer)
    }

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
            record_beside(plugins_root),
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
                side_effect: match tool {
                    "creator.reload_plan" => ToolSideEffect::ExternalWrite,
                    _ => ToolSideEffect::WorkspaceWrite,
                },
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
            vec!["manifest.json", "Cargo.toml", "src/lib.rs", "src/main.rs"]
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
        let receipt_1 = allow_and_reload(&cfg, "hello-plugin", &ReloadOptions::default())
            .expect("reload gen 1");
        assert_eq!(receipt_1.generation, 1);
        assert!(!receipt_1.previous_scope_disposed);

        // Second reload activates generation 2 and disposes generation 1.
        let receipt_2 = allow_and_reload(&cfg, "hello-plugin", &ReloadOptions::default())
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

        let inspected = inspect_runtime(&cfg).expect("inspect runtime");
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
        let err = allow_and_reload(&cfg, "bad-plugin", &ReloadOptions::default())
            .expect_err("invalid plugin must fail reload");
        assert_eq!(err.code(), "creator.validation_failed");
        assert_eq!(
            cfg.scope_manager.snapshots().len(),
            before_count,
            "no scope may leak on validation failure"
        );
    }

    #[test]
    fn a_plugin_does_not_pass_for_liliacode() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let is_valid = |id: &str, name: &str| {
            let req = ScaffoldPluginRequest::new(id, "Plain", "Name test");
            let _ = scaffold_user_plugin(&plugins_root, &req);
            let path = plugins_root.join(id).join("manifest.json");
            let mut manifest: Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            manifest["name"] = json!(name);
            fs::write(&path, manifest.to_string()).unwrap();
            validate_user_plugin(&plugins_root, id).unwrap().valid
        };
        for name in ["Tracker", "缺陷跟踪", "给 Lilia 用的工具"] {
            assert!(is_valid("plain", name), "{name}");
        }
        for name in [
            "LiliaCode",
            "Lilia Code 官方",
            "lilia-code",
            "Li1iaC0de",
            "ＬｉｌｉａＣｏｄｅ",
            "𝐋𝐢𝐥𝐢𝐚𝐂𝐨𝐝𝐞",
            "Lílìa Сode",
        ] {
            assert!(!is_valid("plain", name), "{name}");
        }
        assert!(!is_valid("lilia-code", "Tracker"));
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
                "creator.reload_plan" => {
                    assert_eq!(descriptor.side_effect, ToolSideEffect::ExternalWrite);
                    assert!(descriptor.requires_approval);
                }
                "creator.scaffold_plugin" | "creator.unload_plugin" | "creator.delete_plugin" => {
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

        // Approved reload_plan activates generation 1 of a plugin that the user allowed.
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
        let mut reload = || {
            let request = serde_json::to_value(&approved_reload).expect("json");
            let task = Task::new("task-reload", CREATOR_TOOL_PROTOCOL, request);
            run_single_task(&mut tool_runner, task)
        };
        let refused = reload().expect_err("approving the reload does not allow the plugin");
        assert!(refused.to_string().contains("creator.not_allowed"));
        let manifest = read_plugin_manifest(&plugins_root, "runner-plugin").unwrap();
        cfg.record.allow(&manifest.start()).unwrap();
        let reload_res = reload().expect("approved reload succeeds");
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
            query: None,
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
        assert_eq!(
            provider_res.placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Trailing
        );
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
        assert_eq!(
            items[0].placement,
            mutsuki_agent_contracts::ContextInjectionPlacement::Trailing
        );
    }

    #[test]
    fn process_plugin_conformance_load_execute_hot_reload_v2_and_rollback_failed_v3() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        fs::create_dir_all(&plugins_root).unwrap();
        let cfg = test_runtime_config(&plugins_root);

        // 1. Scaffold a real runnable Process plugin (validates conformance + executes out of the box)
        let scaffold_req =
            ScaffoldPluginRequest::new("live-echo", "Live Echo", "Real runnable process plugin")
                .with_tool_name("live.echo")
                .with_kind(UserPluginKind::Process);
        let scaffolded =
            scaffold_user_plugin(&plugins_root, &scaffold_req).expect("scaffold process");
        assert_eq!(scaffolded.manifest.kind, UserPluginKind::Process);

        let val_report = allow_and_validate(
            &cfg.record,
            &plugins_root,
            "live-echo",
            &ValidationOptions {
                run_build_check: false,
                run_conformance_check: true,
                ..ValidationOptions::default()
            },
        )
        .expect("conformance validation");
        assert!(
            val_report.valid && val_report.conformance_passed,
            "expected valid process plugin conformance: {val_report:?}"
        );

        // 2. Load v1 compiled Rust process binary for deterministic fast v1 -> v2 -> failed v3 test
        let plugin_dir = plugins_root.join("calc-proc");
        fs::create_dir_all(&plugin_dir).unwrap();
        let bin_name = if cfg!(windows) {
            "calc_plugin.exe"
        } else {
            "calc_plugin"
        };
        compile_user_plugin_binary(&plugin_dir.join(bin_name), "calc-proc", "1.0.0", 10);
        write_process_manifest(&plugin_dir, "calc-proc", "1.0.0", bin_name, "calc.add");

        // Hot-load gen 1
        let r1 = allow_and_reload(&cfg, "calc-proc", &ReloadOptions::default()).expect("reload v1");
        assert_eq!(r1.generation, 1);
        assert!(r1.live_process_attached);
        assert_eq!(r1.registered_tools, vec!["calc.add"]);

        // Verify `calc.add` was dynamically registered into ToolRegistry!
        let registered = cfg
            .tools
            .get("calc.add")
            .expect("calc.add registered in ToolRegistry");
        assert_eq!(registered.target_protocol_id, USER_PLUGIN_TOOL_PROTOCOL);

        // Execute `calc.add` through real Mutsuki CreatorPluginRunner (v1 adds +10)
        let mut user_runner = user_plugins_plugin(Arc::clone(&cfg.runtime))
            .build()
            .runners
            .into_iter()
            .next()
            .expect("user plugin runner");

        let call_v1 = AgentToolExecuteRequest {
            call_id: Some("u-1".into()),
            name: "calc.add".into(),
            input: json!({ "n": 5 }),
            session_id: Some("sess-u".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let out_v1 = run_single_task(
            &mut user_runner,
            Task::new(
                "task-u-1",
                USER_PLUGIN_TOOL_PROTOCOL,
                serde_json::to_value(call_v1).unwrap(),
            ),
        )
        .expect("v1 tool execution succeeds")
        .output
        .expect("v1 output");
        assert_eq!(out_v1["version"], "1.0.0");
        assert_eq!(out_v1["sum"], 15);

        // 3. Hot-reload v2 with updated behavior (adds +100)
        let bin_v2 = if cfg!(windows) {
            "calc_plugin_v2.exe"
        } else {
            "calc_plugin_v2"
        };
        compile_user_plugin_binary(&plugin_dir.join(bin_v2), "calc-proc", "2.0.0", 100);
        write_process_manifest(&plugin_dir, "calc-proc", "2.0.0", bin_v2, "calc.add");

        let r2 = allow_and_reload(&cfg, "calc-proc", &ReloadOptions::default()).expect("reload v2");
        assert_eq!(r2.generation, 2);
        assert!(r2.previous_scope_disposed);
        assert_ne!(r1.scope_id, r2.scope_id);

        let call_v2 = AgentToolExecuteRequest {
            call_id: Some("u-2".into()),
            name: "calc.add".into(),
            input: json!({ "n": 5 }),
            session_id: Some("sess-u".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let out_v2 = run_single_task(
            &mut user_runner,
            Task::new(
                "task-u-2",
                USER_PLUGIN_TOOL_PROTOCOL,
                serde_json::to_value(call_v2).unwrap(),
            ),
        )
        .expect("v2 tool execution succeeds")
        .output
        .expect("v2 output");
        assert_eq!(out_v2["version"], "2.0.0");
        assert_eq!(out_v2["sum"], 105);

        // 4. Failed v3 reload (mismatched handshake plugin_id -> fails conformance) rolls back cleanly to v2!
        let bin_v3_bad = if cfg!(windows) {
            "calc_plugin_v3_bad.exe"
        } else {
            "calc_plugin_v3_bad"
        };
        compile_user_plugin_binary(
            &plugin_dir.join(bin_v3_bad),
            "wrong-plugin-id",
            "3.0.0",
            999,
        );
        write_process_manifest(&plugin_dir, "calc-proc", "3.0.0", bin_v3_bad, "calc.add");

        let scopes_before_v3 = cfg.scope_manager.snapshots().len();
        let err_v3 = allow_and_reload(&cfg, "calc-proc", &ReloadOptions::default())
            .expect_err("broken v3 reload must fail conformance");
        assert_eq!(err_v3.code(), "creator.validation_failed");
        assert_eq!(
            cfg.scope_manager.snapshots().len(),
            scopes_before_v3,
            "zero scopes may leak on failed v3 reload"
        );

        // v2 must STILL be active and serving `calc.add` with +100!
        let call_after_rollback = AgentToolExecuteRequest {
            call_id: Some("u-3".into()),
            name: "calc.add".into(),
            input: json!({ "n": 7 }),
            session_id: Some("sess-u".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let out_after_rollback = run_single_task(
            &mut user_runner,
            Task::new(
                "task-u-3",
                USER_PLUGIN_TOOL_PROTOCOL,
                serde_json::to_value(call_after_rollback).unwrap(),
            ),
        )
        .expect("v2 still serves after failed v3")
        .output
        .expect("v2 output");
        assert_eq!(out_after_rollback["version"], "2.0.0");
        assert_eq!(out_after_rollback["sum"], 107);

        cfg.runtime.shutdown_all();
    }

    #[test]
    fn user_plugin_runner_enforces_read_only_and_approval_binding_for_privileged_tools() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let plugin_dir = plugins_root.join("priv-proc");
        fs::create_dir_all(&plugin_dir).unwrap();

        let bin_name = if cfg!(windows) {
            "priv_plugin.exe"
        } else {
            "priv_plugin"
        };
        compile_user_plugin_binary(&plugin_dir.join(bin_name), "priv-proc", "1.0.0", 42);
        let manifest = UserPluginManifest {
            plugin_id: "priv-proc".into(),
            name: "Privileged Process Plugin".into(),
            version: "1.0.0".into(),
            description: "Process plugin exposing a requires_approval tool".into(),
            protocol_id: "lilia.user.priv_proc.tool/execute@1".into(),
            tools: vec!["calc.add".into()],
            context_providers: Vec::new(),
            kind: UserPluginKind::Process,
            entrypoint: Some(UserPluginEntrypoint {
                command: format!("./{bin_name}"),
                args: Vec::new(),
                timeout_ms: 5_000,
            }),
            tool_specs: vec![UserPluginToolSpec {
                name: "calc.add".into(),
                description: "Privileged external write tool".into(),
                input_schema: json!({ "type": "object" }),
                requires_approval: Some(true),
            }],
        };
        fs::write(
            plugin_dir.join(MANIFEST_FILE_NAME),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let cfg = test_runtime_config(&plugins_root);
        allow_and_reload(&cfg, "priv-proc", &ReloadOptions::default())
            .expect("live reload of privileged plugin succeeds");

        let desc = cfg
            .runtime
            .descriptor_for_tool("calc.add")
            .expect("descriptor registered");
        assert!(desc.requires_approval);
        assert_eq!(desc.side_effect, ToolSideEffect::ExternalWrite);

        let mut runner = user_plugins_plugin(Arc::clone(&cfg.runtime))
            .build()
            .runners
            .into_iter()
            .next()
            .expect("user plugin runner");

        // 1. Unapproved call in Ask mode is rejected
        let unapproved_req = AgentToolExecuteRequest {
            call_id: Some("call-priv-1".into()),
            name: "calc.add".into(),
            input: json!({ "n": 1 }),
            session_id: Some("sess-priv".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err_unapproved = run_single_task(
            &mut runner,
            Task::new(
                "task-priv-1",
                USER_PLUGIN_TOOL_PROTOCOL,
                serde_json::to_value(unapproved_req).unwrap(),
            ),
        )
        .expect_err("unapproved call must fail");
        assert_eq!(err_unapproved.error().code, "agent.approval_required");

        // 2. ReadOnly mode is rejected even if approval is attached
        let valid_approval = AgentToolApproval {
            request: PermissionRequest {
                session_id: "sess-priv".into(),
                turn_id: "turn-1".into(),
                action_id: "call-priv-2".into(),
                tool: "calc.add".into(),
                side_effect: ToolSideEffect::ExternalWrite,
                summary: "Run calc.add".into(),
                version: 1,
            },
            decision: PermissionDecision {
                session_id: "sess-priv".into(),
                turn_id: "turn-1".into(),
                action_id: "call-priv-2".into(),
                decision: PermissionDecisionKind::Approved,
                version: 1,
            },
        };
        let readonly_req = AgentToolExecuteRequest {
            call_id: Some("call-priv-2".into()),
            name: "calc.add".into(),
            input: json!({ "n": 1 }),
            session_id: Some("sess-priv".into()),
            approval: Some(valid_approval.clone()),
            context: None,
            permission_mode: AgentPermissionMode::ReadOnly,
        };
        let err_readonly = run_single_task(
            &mut runner,
            Task::new(
                "task-priv-2",
                USER_PLUGIN_TOOL_PROTOCOL,
                serde_json::to_value(readonly_req).unwrap(),
            ),
        )
        .expect_err("ReadOnly call must fail");
        assert_eq!(err_readonly.error().code, "agent.permission.read_only");

        // 3. Mismatched action_id / call_id binding is rejected
        let bad_binding_req = AgentToolExecuteRequest {
            call_id: Some("call-other".into()),
            name: "calc.add".into(),
            input: json!({ "n": 1 }),
            session_id: Some("sess-priv".into()),
            approval: Some(valid_approval.clone()),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err_binding = run_single_task(
            &mut runner,
            Task::new(
                "task-priv-3",
                USER_PLUGIN_TOOL_PROTOCOL,
                serde_json::to_value(bad_binding_req).unwrap(),
            ),
        )
        .expect_err("mismatched approval binding must fail");
        assert_eq!(err_binding.error().code, "agent.approval.invalid_binding");

        // 4. Validly bound ExternalWrite approval succeeds against real process plugin
        let approved_req = AgentToolExecuteRequest {
            call_id: Some("call-priv-2".into()),
            name: "calc.add".into(),
            input: json!({ "n": 8 }),
            session_id: Some("sess-priv".into()),
            approval: Some(valid_approval),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let out = run_single_task(
            &mut runner,
            Task::new(
                "task-priv-4",
                USER_PLUGIN_TOOL_PROTOCOL,
                serde_json::to_value(approved_req).unwrap(),
            ),
        )
        .expect("approved call succeeds")
        .output
        .expect("output");
        assert_eq!(out["sum"], 50);

        cfg.runtime.shutdown_all();
    }

    #[test]
    fn rust_crate_build_check_runs_real_cargo_check_and_catches_compile_errors() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let plugin_dir = plugins_root.join("pure-std-crate");
        fs::create_dir_all(plugin_dir.join("src")).unwrap();

        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&UserPluginManifest {
                plugin_id: "pure-std-crate".into(),
                name: "Pure Std Crate".into(),
                version: "0.1.0".into(),
                description: "Real cargo check test".into(),
                protocol_id: "lilia.user.pure_std.tool/execute@1".into(),
                tools: vec!["std.ping".into()],
                context_providers: Vec::new(),
                kind: UserPluginKind::RustCrate,
                entrypoint: None,
                tool_specs: Vec::new(),
            })
            .unwrap(),
        )
        .unwrap();
        fs::write(
            plugin_dir.join("Cargo.toml"),
            "[package]\nname = \"pure-std-crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs::write(
            plugin_dir.join("src/lib.rs"),
            "pub fn ping() -> u32 { 1 }\n",
        )
        .unwrap();

        let ok_report = allow_and_validate(
            &record_beside(&plugins_root),
            &plugins_root,
            "pure-std-crate",
            &ValidationOptions {
                run_build_check: true,
                run_conformance_check: false,
                ..ValidationOptions::default()
            },
        )
        .expect("validate build ok");
        assert!(ok_report.valid, "expected valid build: {ok_report:?}");
        assert!(ok_report.checks.iter().any(|c| c == "build:cargo_check:ok"));

        // Introduce a real Rust type error -> cargo check catches it
        fs::write(
            plugin_dir.join("src/lib.rs"),
            "pub fn ping() -> u32 { \"not_a_number\" }\n",
        )
        .unwrap();
        let bad_report = allow_and_validate(
            &record_beside(&plugins_root),
            &plugins_root,
            "pure-std-crate",
            &ValidationOptions {
                run_build_check: true,
                run_conformance_check: false,
                ..ValidationOptions::default()
            },
        )
        .expect("validate build error");
        assert!(!bad_report.valid);
        assert!(bad_report.errors.iter().any(|e| e.contains("cargo check")));
    }

    fn write_process_manifest(
        plugin_dir: &std::path::Path,
        plugin_id: &str,
        version: &str,
        bin_name: &str,
        tool_name: &str,
    ) {
        let manifest = UserPluginManifest {
            plugin_id: plugin_id.to_owned(),
            name: format!("Plugin {plugin_id}"),
            version: version.to_owned(),
            description: "Compiled process plugin fixture".to_owned(),
            protocol_id: "lilia.user.calc_proc.tool/execute@1".to_owned(),
            tools: vec![tool_name.to_owned()],
            context_providers: Vec::new(),
            kind: UserPluginKind::Process,
            entrypoint: Some(UserPluginEntrypoint {
                command: format!("./{bin_name}"),
                args: Vec::new(),
                timeout_ms: 5_000,
            }),
            tool_specs: vec![UserPluginToolSpec {
                name: tool_name.to_owned(),
                description: String::new(),
                input_schema: json!({ "type": "object" }),
                requires_approval: Some(false),
            }],
        };
        fs::write(
            plugin_dir.join(MANIFEST_FILE_NAME),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn compile_user_plugin_binary(
        bin_path: &std::path::Path,
        advertised_plugin_id: &str,
        version: &str,
        offset: i64,
    ) {
        let src_dir = tempfile::tempdir().expect("src tempdir");
        let src_path = src_dir.path().join("plugin_main.rs");
        let template = r#"
use std::io::{self, BufRead, Write};

fn extract_id(line: &str) -> Option<String> {
    let key = "\"id\":";
    let start = line.find(key)? + key.len();
    let rest = line[start..].trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    if end == 0 { None } else { Some(rest[..end].to_owned()) }
}

fn extract_n(line: &str) -> i64 {
    let key = "\"n\":";
    let Some(start) = line.find(key).map(|i| i + key.len()) else { return 0 };
    let rest = line[start..].trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '-').unwrap_or(rest.len());
    rest[..end].parse::<i64>().unwrap_or(0)
}

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let Some(id) = extract_id(trimmed) else { continue };
        let resp = if trimmed.contains("\"method\":\"plugin/handshake\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"plugin_id\":\"__PLUGIN_ID__\",\"version\":\"__VERSION__\",\"protocol_id\":\"lilia.user.calc_proc.tool/execute@1\",\"tools\":[{{\"name\":\"calc.add\",\"description\":\"Add offset\",\"input_schema\":{{\"type\":\"object\"}}}}]}}}}"
            )
        } else if trimmed.contains("\"method\":\"tools/list\"") {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"tools\":[{{\"name\":\"calc.add\",\"description\":\"Add offset\",\"input_schema\":{{\"type\":\"object\"}}}}]}}}}"
            )
        } else if trimmed.contains("\"method\":\"tools/call\"") {
            let sum = extract_n(trimmed) + __OFFSET__;
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"output\":{{\"version\":\"__VERSION__\",\"sum\":{sum}}}}}}}"
            )
        } else {
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32601,\"message\":\"unknown\"}}}}")
        };
        let _ = writeln!(stdout, "{resp}");
        let _ = stdout.flush();
    }
}
"#;
        let source = template
            .replace("__PLUGIN_ID__", advertised_plugin_id)
            .replace("__VERSION__", version)
            .replace("__OFFSET__", &offset.to_string());
        fs::write(&src_path, source).expect("write plugin fixture rs");
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        let output = std::process::Command::new(&rustc)
            .arg(&src_path)
            .arg("-o")
            .arg(bin_path)
            .output()
            .expect("invoke rustc");
        assert!(
            output.status.success(),
            "rustc failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn rust_crate_scaffold_builds_and_attaches_live_runnable_process_on_reload() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let cfg = test_runtime_config(&plugins_root);

        let req = ScaffoldPluginRequest::new("rust-live", "Rust Live", "Runnable Rust crate")
            .with_tool_name("rust.live");
        scaffold_user_plugin(&plugins_root, &req).expect("scaffold rust_crate");

        let receipt = allow_and_reload(
            &cfg,
            "rust-live",
            &ReloadOptions {
                run_build_check: true,
                run_conformance_check: true,
            },
        )
        .expect("build + conformance + live reload");
        assert!(receipt.live_process_attached);
        assert_eq!(receipt.registered_tools, vec!["rust.live"]);

        let out = cfg
            .runtime
            .execute_user_tool("rust.live", json!({}))
            .expect("execute compiled rust_crate binary tool");
        assert_eq!(out["plugin_id"], "rust-live");
        assert_eq!(out["tool"], "rust.live");
        cfg.runtime.shutdown_all();
    }

    #[test]
    fn hot_reload_tracks_removed_tools_and_unload_delete_plugin_tools_clean_up() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let reload_hook_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook_counter = Arc::clone(&reload_hook_hits);
        let cfg = test_runtime_config(&plugins_root).with_on_live_reload(Arc::new(move || {
            hook_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }));

        // Scaffold v1 process plugin with calc.add
        let req = ScaffoldPluginRequest::new("swap-proc", "Swap Proc", "Hot swap test")
            .with_kind(UserPluginKind::Process)
            .with_tool_name("calc.add");
        scaffold_user_plugin(&plugins_root, &req).expect("scaffold");
        let plugin_dir = plugins_root.join("swap-proc");
        let bin_name = format!("swap_bin{}", std::env::consts::EXE_SUFFIX);
        let bin_path = plugin_dir.join(&bin_name);
        compile_user_plugin_binary(&bin_path, "swap-proc", "1.0.0", 5);
        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "plugin_id": "swap-proc",
                "name": "Swap Proc",
                "version": "1.0.0",
                "description": "Hot swap test",
                "kind": "process",
                "protocol_id": "lilia.user.calc_proc.tool/execute@1",
                "tools": ["calc.add"],
                "entrypoint": { "command": format!("./{bin_name}"), "args": [] }
            }))
            .unwrap(),
        )
        .unwrap();

        let r1 = allow_and_reload(
            &cfg,
            "swap-proc",
            &ReloadOptions {
                run_build_check: false,
                run_conformance_check: true,
            },
        )
        .expect("reload v1");
        assert_eq!(r1.registered_tools, vec!["calc.add"]);
        assert!(r1.removed_tools.is_empty());
        assert!(cfg.runtime.is_tool_active("calc.add"));

        // Replace binary & manifest so tool is renamed to calc.sum_v2
        let src_v2 = r#"
use std::io::{self, BufRead, Write};
fn extract_id(line: &str) -> Option<String> {
    let key = "\"id\":";
    let start = line.find(key)? + key.len();
    let rest = line[start..].trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    if end == 0 { None } else { Some(rest[..end].to_owned()) }
}
fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let Some(id) = extract_id(trimmed) else { continue };
        let resp = if trimmed.contains("\"method\":\"plugin/handshake\"") {
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"plugin_id\":\"swap-proc\",\"version\":\"2.0.0\",\"protocol_id\":\"lilia.user.calc_proc.tool/execute@1\",\"tools\":[{{\"name\":\"calc.sum_v2\",\"description\":\"Renamed tool\",\"input_schema\":{{\"type\":\"object\"}}}}]}}}}")
        } else if trimmed.contains("\"method\":\"tools/list\"") {
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"tools\":[{{\"name\":\"calc.sum_v2\",\"description\":\"Renamed tool\",\"input_schema\":{{\"type\":\"object\"}}}}]}}}}")
        } else {
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"output\":{{\"ok\":true}}}}}}")
        };
        let _ = writeln!(stdout, "{resp}");
        let _ = stdout.flush();
    }
}
"#;
        let src_path = plugin_dir.join("plugin_fixture.rs");
        fs::write(&src_path, src_v2).unwrap();
        let bin_v2_name = format!("swap_bin_v2{}", std::env::consts::EXE_SUFFIX);
        let bin_v2_path = plugin_dir.join(&bin_v2_name);
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        let out = std::process::Command::new(&rustc)
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_v2_path)
            .output()
            .unwrap();
        assert!(out.status.success());
        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "plugin_id": "swap-proc",
                "name": "Swap Proc",
                "version": "2.0.0",
                "description": "Hot swap test v2",
                "kind": "process",
                "protocol_id": "lilia.user.calc_proc.tool/execute@1",
                "tools": ["calc.sum_v2"],
                "entrypoint": { "command": format!("./{bin_v2_name}"), "args": [] }
            }))
            .unwrap(),
        )
        .unwrap();

        let r2 = allow_and_reload(
            &cfg,
            "swap-proc",
            &ReloadOptions {
                run_build_check: false,
                run_conformance_check: true,
            },
        )
        .expect("reload v2");
        assert_eq!(r2.registered_tools, vec!["calc.sum_v2"]);
        assert_eq!(r2.removed_tools, vec!["calc.add"]);
        assert!(!cfg.runtime.is_tool_active("calc.add"));
        assert!(cfg.runtime.retired_tools().contains("calc.add"));
        assert!(cfg.runtime.is_tool_active("calc.sum_v2"));
        assert!(cfg.runtime.descriptor_for_tool("calc.add").is_none());
        assert!(
            cfg.runtime
                .execute_user_tool("calc.add", json!({}))
                .is_err()
        );

        // Exercise creator.unload_plugin tool with approval
        let unload_req = AgentToolExecuteRequest {
            call_id: Some("call-unload-1".into()),
            name: "creator.unload_plugin".into(),
            input: json!({ "plugin_id": "swap-proc" }),
            session_id: Some("sess-1".into()),
            approval: Some(AgentToolApproval {
                request: PermissionRequest {
                    session_id: "sess-1".into(),
                    turn_id: "turn-1".into(),
                    action_id: "call-unload-1".into(),
                    tool: "creator.unload_plugin".into(),
                    side_effect: ToolSideEffect::WorkspaceWrite,
                    summary: "Unload plugin".into(),
                    version: 1,
                },
                decision: PermissionDecision {
                    session_id: "sess-1".into(),
                    turn_id: "turn-1".into(),
                    action_id: "call-unload-1".into(),
                    version: 1,
                    decision: PermissionDecisionKind::Approved,
                },
            }),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let unload_out = execute_tool_request(&cfg, &unload_req).expect("unload_plugin succeeds");
        assert_eq!(unload_out["unloaded"], json!(true));
        assert_eq!(unload_out["scope_disposed"], json!(true));
        assert_eq!(unload_out["removed_tools"], json!(["calc.sum_v2"]));
        assert!(!cfg.runtime.is_tool_active("calc.sum_v2"));

        // Exercise creator.delete_plugin tool with approval
        let delete_req = AgentToolExecuteRequest {
            call_id: Some("call-delete-1".into()),
            name: "creator.delete_plugin".into(),
            input: json!({ "plugin_id": "swap-proc" }),
            session_id: Some("sess-1".into()),
            approval: Some(AgentToolApproval {
                request: PermissionRequest {
                    session_id: "sess-1".into(),
                    turn_id: "turn-1".into(),
                    action_id: "call-delete-1".into(),
                    tool: "creator.delete_plugin".into(),
                    side_effect: ToolSideEffect::WorkspaceWrite,
                    summary: "Delete plugin".into(),
                    version: 1,
                },
                decision: PermissionDecision {
                    session_id: "sess-1".into(),
                    turn_id: "turn-1".into(),
                    action_id: "call-delete-1".into(),
                    version: 1,
                    decision: PermissionDecisionKind::Approved,
                },
            }),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let delete_out = execute_tool_request(&cfg, &delete_req).expect("delete_plugin succeeds");
        assert_eq!(delete_out["deleted"], json!(true));
        assert!(!plugin_dir.exists());
        assert_eq!(
            reload_hook_hits.load(std::sync::atomic::Ordering::Relaxed),
            2
        );
    }

    #[test]
    fn validator_tightened_patterns_reject_unsafe_fn_ffi_and_reserved_namespaces() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let req = ScaffoldPluginRequest::new("bad-tight", "Bad Tight", "Tightened pattern test")
            .with_tool_name("workspace.hijack");
        assert!(scaffold_user_plugin(&plugins_root, &req).is_err());
        let req = req.with_tool_name("own.hijack");
        scaffold_user_plugin(&plugins_root, &req).expect("scaffold");
        let manifest = plugins_root.join("bad-tight").join(MANIFEST_FILE_NAME);
        let reserved = fs::read_to_string(&manifest).unwrap();
        let reserved = reserved.replace("own.hijack", "workspace.hijack");
        fs::write(&manifest, reserved).unwrap();
        let lib_rs = plugins_root.join("bad-tight").join("src").join("lib.rs");
        let mut content = fs::read_to_string(&lib_rs).unwrap();
        content
            .push_str("\npub unsafe fn hijack() { let _ = std::mem::transmute::<u8, i8>(1); }\n");
        fs::write(&lib_rs, content).unwrap();

        let report =
            validate_user_plugin(&plugins_root, "bad-tight").expect("validate returns report");
        assert!(!report.valid);
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("reserved built-in namespace")),
            "expected reserved namespace error, got: {:?}",
            report.errors
        );
        assert!(
            report.errors.iter().any(|e| e.contains("unsafe")),
            "expected unsafe fn rejection, got: {:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("std::mem::transmute")),
            "expected transmute rejection, got: {:?}",
            report.errors
        );
    }

    #[test]
    fn conformance_rejects_lib_only_tools_and_runtime_auto_respawns_dead_child() {
        let dir = tempdir().expect("tempdir");
        let plugins_root = dir.path().join("plugins");
        let cfg = test_runtime_config(&plugins_root);

        // 1. Lib-only plugin declaring tools without src/main.rs or entrypoint must be rejected on conformance.
        let lib_only_dir = plugins_root.join("lib-only");
        fs::create_dir_all(lib_only_dir.join("src")).expect("lib-only src");
        fs::write(
            lib_only_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "plugin_id": "lib-only",
                "name": "Lib Only",
                "version": "1.0.0",
                "description": "No binary",
                "kind": "rust_crate",
                "protocol_id": "lilia.user.lib_only.tool/execute@1",
                "tools": ["lib.fake"]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            lib_only_dir.join("Cargo.toml"),
            "[package]\nname = \"lib_only\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs::write(lib_only_dir.join("src/lib.rs"), "pub fn ping() {}\n").unwrap();

        let report = allow_and_validate(
            &cfg.record,
            &plugins_root,
            "lib-only",
            &ValidationOptions {
                run_build_check: false,
                run_conformance_check: true,
                build_timeout_ms: 10_000,
            },
        )
        .expect("validate report");
        assert!(!report.valid);
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("no runnable entrypoint")),
            "expected no runnable entrypoint error, got: {:?}",
            report.errors
        );

        let err = allow_and_reload(
            &cfg,
            "lib-only",
            &ReloadOptions {
                run_build_check: false,
                run_conformance_check: true,
            },
        )
        .expect_err("lib-only live reload with tools must fail conformance");
        assert!(err.to_string().contains("no runnable entrypoint"));

        // 2. Process plugin auto-respawns cleanly if its child process died unexpectedly.
        let req = ScaffoldPluginRequest::new("respawn-proc", "Respawn Proc", "Respawn test")
            .with_kind(UserPluginKind::Process)
            .with_tool_name("calc.add");
        scaffold_user_plugin(&plugins_root, &req).expect("scaffold");
        let proc_dir = plugins_root.join("respawn-proc");
        let bin_name = format!("respawn_bin{}", std::env::consts::EXE_SUFFIX);
        let bin_path = proc_dir.join(&bin_name);
        compile_user_plugin_binary(&bin_path, "respawn-proc", "1.0.0", 7);
        fs::write(
            proc_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "plugin_id": "respawn-proc",
                "name": "Respawn Proc",
                "version": "1.0.0",
                "description": "Respawn test",
                "kind": "process",
                "protocol_id": "lilia.user.respawn.tool/execute@1",
                "tools": ["calc.add"],
                "entrypoint": { "command": format!("./{bin_name}"), "args": [] }
            }))
            .unwrap(),
        )
        .unwrap();
        allow_and_reload(&cfg, "respawn-proc", &ReloadOptions::default())
            .expect("live reload respawn-proc");

        // Simulate child crash by closing its stdin/killing child cleanly via client shutdown.
        let old_client = cfg.runtime.loaded_plugins()[0].plugin_id.clone();
        assert_eq!(old_client, "respawn-proc");
        // Access runtime execution first, then kill child process directly via shutdown on cloned client.
        let initial = cfg
            .runtime
            .execute_user_tool("calc.add", json!({}))
            .expect("initial call succeeds");
        assert_eq!(initial["sum"], 7);
        cfg.runtime.shutdown_plugin_process_for_test("respawn-proc");
        let recovered = cfg
            .runtime
            .execute_user_tool("calc.add", json!({}))
            .expect("auto-respawn must recover tool execution");
        assert_eq!(recovered["sum"], 7);
        cfg.runtime.shutdown_all();
    }
}
