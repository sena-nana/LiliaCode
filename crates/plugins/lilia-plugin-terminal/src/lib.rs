pub mod env;
pub mod runner;
pub mod tools;

use std::path::PathBuf;
use std::sync::Arc;

use lilia_plugin_workspace::{
    DEFAULT_MAX_READ_BYTES, StaticWorkspaceResolver, WorkspaceError, WorkspaceResolver,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use env::{SAFE_ENV_VARS, filter_environment, filtered_environment, is_secret_env_key};
pub use runner::run_sandboxed_command;
pub use tools::{
    PLUGIN_ID, TERMINAL_EXEC_TOOL_NAME, TERMINAL_TOOL_PROTOCOL, TOOLS_RUNNER_ID,
    TerminalToolProtocol, TerminalToolRunner, execute_tool_request, tool_descriptors, tools_plugin,
};

/// Default per-command wall-clock timeout (30 seconds).
pub const DEFAULT_MAX_TIMEOUT_MS: u64 = 30_000;
/// Default combined stdout/stderr capture limit (128 KiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 128 * 1024;

/// Structured errors produced by `lilia-plugin-terminal`.
#[derive(Debug, Error)]
pub enum TerminalError {
    #[error("invalid terminal input: {0}")]
    InvalidInput(String),
    #[error("workspace sandbox error: {0}")]
    Workspace(#[from] WorkspaceError),
    #[error("failed to spawn `{program}`: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("terminal I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl TerminalError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "agent.invalid_input",
            Self::Workspace(err) => err.code(),
            Self::Spawn { .. } => "terminal.spawn_failed",
            Self::Io(_) => "terminal.io",
        }
    }
}

/// Configuration for the LiliaCode sandboxed terminal plugin.
#[derive(Clone, Serialize, Deserialize)]
pub struct TerminalPluginConfig {
    pub workspace_root: PathBuf,
    pub max_timeout_ms: u64,
    pub max_output_bytes: usize,
    #[serde(skip)]
    resolver: Option<Arc<dyn WorkspaceResolver>>,
}

impl std::fmt::Debug for TerminalPluginConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalPluginConfig")
            .field("workspace_root", &self.workspace_root)
            .field("max_timeout_ms", &self.max_timeout_ms)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("has_custom_resolver", &self.resolver.is_some())
            .finish()
    }
}

impl PartialEq for TerminalPluginConfig {
    fn eq(&self, other: &Self) -> bool {
        self.workspace_root == other.workspace_root
            && self.max_timeout_ms == other.max_timeout_ms
            && self.max_output_bytes == other.max_output_bytes
    }
}

impl Eq for TerminalPluginConfig {}

impl TerminalPluginConfig {
    /// Creates a terminal plugin configuration bound to `workspace_root` with default limits.
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            max_timeout_ms: DEFAULT_MAX_TIMEOUT_MS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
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
                DEFAULT_MAX_READ_BYTES,
            ))
        })
    }

    pub fn with_max_timeout_ms(mut self, max_timeout_ms: u64) -> Self {
        self.max_timeout_ms = max_timeout_ms;
        self
    }

    pub fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }
}

/// Direct process execution request executed inside a [`lilia_plugin_workspace::WorkspaceSandbox`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalExecRequest {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

impl TerminalExecRequest {
    /// Creates a minimal execution request for `program` with empty args and default limits.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            timeout_ms: None,
            max_output_bytes: None,
        }
    }
}

/// Bounded result returned by [`run_sandboxed_command`] and `terminal.exec`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalExecOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub duration_ms: u64,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use lilia_plugin_workspace::WorkspaceSandbox;
    use mutsuki_agent_contracts::{
        AgentPermissionMode, AgentToolApproval, AgentToolExecuteRequest, PermissionDecision,
        PermissionDecisionKind, PermissionRequest, ToolSideEffect, ToolTargetPayloadMode,
    };
    use mutsuki_runtime_contracts::{
        BatchEntry, BatchPayload, DispatchLane, OrderingRequirement, RunnerContext, RunnerResult,
        Task, WorkBatch, WorkResourcePlan,
    };
    use serde_json::json;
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

    fn approval_for_exec(
        session_id: &str,
        turn_id: &str,
        action_id: &str,
        version: u64,
        decision: PermissionDecisionKind,
    ) -> AgentToolApproval {
        AgentToolApproval {
            request: PermissionRequest {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: action_id.to_owned(),
                tool: TERMINAL_EXEC_TOOL_NAME.to_owned(),
                side_effect: ToolSideEffect::ExternalWrite,
                summary: "Execute terminal command".to_owned(),
                version,
            },
            decision: PermissionDecision {
                session_id: session_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action_id: action_id.to_owned(),
                version,
                decision,
            },
        }
    }

    fn echo_program_and_args(text: &str) -> (String, Vec<String>) {
        if cfg!(windows) {
            (
                "cmd".to_owned(),
                vec!["/C".to_owned(), format!("echo {text}")],
            )
        } else {
            (
                "sh".to_owned(),
                vec!["-c".to_owned(), format!("printf '%s\\n' '{text}'")],
            )
        }
    }

    fn pwd_program_and_args() -> (String, Vec<String>) {
        if cfg!(windows) {
            ("cmd".to_owned(), vec!["/C".to_owned(), "cd".to_owned()])
        } else {
            ("pwd".to_owned(), Vec::new())
        }
    }

    fn sleep_program_and_args() -> (String, Vec<String>) {
        if cfg!(windows) {
            (
                "ping".to_owned(),
                vec!["-n".to_owned(), "10".to_owned(), "127.0.0.1".to_owned()],
            )
        } else {
            ("sleep".to_owned(), vec!["10".to_owned()])
        }
    }

    fn noisy_program_and_args() -> (String, Vec<String>) {
        if cfg!(windows) {
            (
                "cmd".to_owned(),
                vec![
                    "/C".to_owned(),
                    "for /L %i in (1,1,80) do @echo 0123456789abcdef".to_owned(),
                ],
            )
        } else {
            (
                "sh".to_owned(),
                vec![
                    "-c".to_owned(),
                    "i=0; while [ $i -lt 80 ]; do echo 0123456789abcdef; i=$((i+1)); done"
                        .to_owned(),
                ],
            )
        }
    }

    #[test]
    fn filtered_environment_strips_secrets_and_preserves_safe_vars() {
        let synthetic = vec![
            ("PATH", "/usr/bin"),
            ("SYSTEMROOT", "C:\\Windows"),
            ("PATHEXT", ".EXE;.CMD"),
            ("COMSPEC", "C:\\Windows\\System32\\cmd.exe"),
            ("TEMP", "/tmp"),
            ("TMP", "/tmp"),
            ("CARGO_HOME", "/home/user/.cargo"),
            ("RUSTUP_HOME", "/home/user/.rustup"),
            ("HOME", "/home/user"),
            ("USERPROFILE", "C:\\Users\\user"),
            ("LANG", "C.UTF-8"),
            ("LC_ALL", "C.UTF-8"),
            ("MY_API_KEY", "secret-1"),
            ("service_api_key_v2", "secret-2"),
            ("CLIENT_SECRET", "secret-3"),
            ("app_secret_value", "secret-4"),
            ("AUTH_TOKEN", "secret-5"),
            ("session_token", "secret-6"),
            ("DB_PASSWORD", "secret-7"),
            ("user_password_hash", "secret-8"),
            ("CLOUD_CREDENTIAL", "secret-9"),
            ("AWS_ACCESS_KEY_ID", "aws-1"),
            ("aws_region", "us-east-1"),
            ("OPENAI_KEY", "oai-1"),
            ("openai_base_url", "https://example.invalid"),
            ("ANTHROPIC_KEY", "ant-1"),
            ("DEEPSEEK_BASE", "ds-1"),
            ("GH_ENTERPRISE_HOST", "gh-1"),
            ("GITHUB_ACTOR", "octocat"),
        ];

        let filtered = filter_environment(synthetic);

        for safe in SAFE_ENV_VARS {
            assert!(
                filtered.contains_key(*safe),
                "expected safe env var `{safe}` to be preserved"
            );
        }
        assert_eq!(filtered.len(), SAFE_ENV_VARS.len());

        let live = filtered_environment();
        assert!(
            live.keys().all(|key| !is_secret_env_key(key)),
            "filtered_environment leaked a secret-like key"
        );
        assert!(
            live.keys().any(|key| key.eq_ignore_ascii_case("PATH")),
            "expected PATH to be preserved in live environment"
        );
    }

    #[test]
    fn tool_descriptor_declares_external_write_approval_and_process_permission() {
        let descriptors = tool_descriptors();
        assert_eq!(descriptors.len(), 1);
        let tool = &descriptors[0];
        assert_eq!(tool.name, TERMINAL_EXEC_TOOL_NAME);
        assert_eq!(tool.side_effect, ToolSideEffect::ExternalWrite);
        assert!(tool.requires_approval);
        assert_eq!(tool.permissions, vec!["process".to_owned()]);
        assert_eq!(
            tool.target_payload_mode,
            ToolTargetPayloadMode::ExecutionRequest
        );
        assert_eq!(tool.target_protocol_id, TERMINAL_TOOL_PROTOCOL);
    }

    #[test]
    fn runner_rejects_unapproved_or_mismatched_calls_and_executes_approved_command() {
        let root = tempdir().expect("workspace tempdir");
        fs::create_dir_all(root.path().join("subdir")).expect("create subdir");
        let config = TerminalPluginConfig::new(root.path());
        let mut loaded = tools_plugin(config).build();
        assert_eq!(loaded.manifest.plugin_id.as_str(), PLUGIN_ID);
        let mut runner = loaded.runners.pop().expect("terminal runner");

        let (prog, args) = echo_program_and_args("hello-lilia");

        // 1. Missing approval is rejected even under Full permission mode.
        let unapproved = AgentToolExecuteRequest {
            call_id: Some("call-1".into()),
            name: TERMINAL_EXEC_TOOL_NAME.into(),
            input: json!({ "program": prog, "args": args }),
            session_id: Some("sess-1".into()),
            approval: None,
            context: None,
            permission_mode: AgentPermissionMode::Full,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-1",
                TERMINAL_TOOL_PROTOCOL,
                serde_json::to_value(unapproved).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.approval_required");

        // 2. Rejected approval is denied.
        let rejected = AgentToolExecuteRequest {
            call_id: Some("call-2".into()),
            name: TERMINAL_EXEC_TOOL_NAME.into(),
            input: json!({ "program": prog, "args": args }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_exec(
                "sess-1",
                "turn-1",
                "call-2",
                1,
                PermissionDecisionKind::Rejected,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-2",
                TERMINAL_TOOL_PROTOCOL,
                serde_json::to_value(rejected).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.permission.denied");

        // 3. Mismatched call_id is rejected.
        let mismatched = AgentToolExecuteRequest {
            call_id: Some("call-3".into()),
            name: TERMINAL_EXEC_TOOL_NAME.into(),
            input: json!({ "program": prog, "args": args }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_exec(
                "sess-1",
                "turn-1",
                "different-call-id",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-3",
                TERMINAL_TOOL_PROTOCOL,
                serde_json::to_value(mismatched).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.approval.invalid_binding");

        // 4. ReadOnly mode blocks execution even with Approved decision.
        let readonly = AgentToolExecuteRequest {
            call_id: Some("call-4".into()),
            name: TERMINAL_EXEC_TOOL_NAME.into(),
            input: json!({ "program": prog, "args": args }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_exec(
                "sess-1",
                "turn-1",
                "call-4",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::ReadOnly,
        };
        let err = run_single_task(
            &mut runner,
            Task::new(
                "task-4",
                TERMINAL_TOOL_PROTOCOL,
                serde_json::to_value(readonly).unwrap(),
            ),
        )
        .unwrap_err();
        assert_eq!(err.error().code, "agent.permission.read_only");

        // 5. Bound Approved decision executes the command inside sandbox cwd.
        let (pwd_prog, pwd_args) = pwd_program_and_args();
        let approved = AgentToolExecuteRequest {
            call_id: Some("call-5".into()),
            name: TERMINAL_EXEC_TOOL_NAME.into(),
            input: json!({
                "program": pwd_prog,
                "args": pwd_args,
                "cwd": "subdir"
            }),
            session_id: Some("sess-1".into()),
            approval: Some(approval_for_exec(
                "sess-1",
                "turn-1",
                "call-5",
                2,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };
        let res = run_single_task(
            &mut runner,
            Task::new(
                "task-5",
                TERMINAL_TOOL_PROTOCOL,
                serde_json::to_value(approved).unwrap(),
            ),
        )
        .expect("approved terminal execution succeeds");
        let output: TerminalExecOutput =
            serde_json::from_value(res.output.expect("tool output")).expect("decode output");
        assert_eq!(output.exit_code, Some(0));
        assert!(!output.timed_out);
        assert!(!output.truncated);
        let reported_cwd =
            fs::canonicalize(output.stdout.trim()).expect("canonicalize reported cwd");
        let expected_cwd =
            fs::canonicalize(root.path().join("subdir")).expect("canonicalize subdir");
        assert_eq!(reported_cwd, expected_cwd);
    }

    #[test]
    fn run_sandboxed_command_validates_program_and_cwd_and_truncates_output() {
        let root = tempdir().expect("workspace tempdir");
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let config = TerminalPluginConfig::new(root.path()).with_max_output_bytes(128);

        let empty_prog = TerminalExecRequest::new("   ");
        assert!(matches!(
            run_sandboxed_command(&sandbox, &config, &empty_prog).unwrap_err(),
            TerminalError::InvalidInput(_)
        ));

        let (echo_prog, echo_args) = echo_program_and_args("ok");
        let escape_cwd = TerminalExecRequest {
            program: echo_prog,
            args: echo_args,
            cwd: Some("../outside".into()),
            timeout_ms: None,
            max_output_bytes: None,
        };
        assert!(matches!(
            run_sandboxed_command(&sandbox, &config, &escape_cwd).unwrap_err(),
            TerminalError::Workspace(WorkspaceError::PathEscape { .. })
        ));

        let (noisy_prog, noisy_args) = noisy_program_and_args();
        let noisy_req = TerminalExecRequest {
            program: noisy_prog,
            args: noisy_args,
            cwd: None,
            timeout_ms: None,
            max_output_bytes: None,
        };
        let out = run_sandboxed_command(&sandbox, &config, &noisy_req).expect("noisy command runs");
        assert_eq!(out.exit_code, Some(0));
        assert!(!out.timed_out);
        assert!(out.truncated);
        assert!(out.stdout.len() + out.stderr.len() <= 128);
        assert!(!out.stdout.is_empty());
    }

    #[test]
    fn run_sandboxed_command_kills_hung_child_on_timeout() {
        let root = tempdir().expect("workspace tempdir");
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let config = TerminalPluginConfig::new(root.path()).with_max_timeout_ms(150);

        let (sleep_prog, sleep_args) = sleep_program_and_args();
        let req = TerminalExecRequest {
            program: sleep_prog,
            args: sleep_args,
            cwd: None,
            timeout_ms: None,
            max_output_bytes: None,
        };
        let out = run_sandboxed_command(&sandbox, &config, &req).expect("timeout returns output");
        assert!(out.timed_out);
        assert_eq!(out.exit_code, None);
        assert!(
            out.duration_ms < 5_000,
            "expected prompt termination on timeout, took {}ms",
            out.duration_ms
        );
    }
}
