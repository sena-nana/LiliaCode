pub mod env;
pub mod isolation;
pub mod processes;
pub mod pty;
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
pub use isolation::{
    CommandIsolation, CommandIsolationResolver, CommandIsolationSettings, IsolationMechanism,
    IsolationSupport, IsolationUnavailableReason, isolation_support,
};
pub use processes::{
    AgentProcessManager, DEFAULT_MAX_LIVE_PROCESSES, DEFAULT_PROCESS_BUFFER_BYTES,
    DEFAULT_START_WAIT_MS, MAX_PROCESS_WAIT_MS, ProcessInfo, ProcessOutput, ProcessWriteResult,
    TerminalReadRequest, TerminalStartRequest, TerminalStopRequest, TerminalWriteRequest,
};
pub use pty::{
    DEFAULT_PTY_SCROLLBACK_BYTES, PtyEvent, PtyOutputChunk, PtyOutputSubscription, PtySessionInfo,
    PtySessionManager, ShellPreset, list_available_shells,
};
pub use runner::{
    TerminalCancelToken, TerminalStreamChunk, TerminalStreamKind, run_sandboxed_command,
    run_sandboxed_command_streaming,
};
pub use tools::{
    ActiveExecutionGuard, PLUGIN_ID, TERMINAL_EXEC_TOOL_NAME, TERMINAL_LIST_TOOL_NAME,
    TERMINAL_READ_TOOL_NAME, TERMINAL_START_TOOL_NAME, TERMINAL_STOP_TOOL_NAME,
    TERMINAL_TOOL_PROTOCOL, TERMINAL_WRITE_TOOL_NAME, TOOLS_RUNNER_ID, TerminalExecutionTracker,
    TerminalStreamListener, TerminalToolProtocol, TerminalToolRunner, execute_tool_request,
    execute_tool_request_with_cancel, tool_descriptors, tools_plugin,
};

/// Default per-command wall-clock timeout ceiling (10 minutes).
pub const DEFAULT_MAX_TIMEOUT_MS: u64 = 600_000;
/// Default per-command wall-clock timeout when a request omits `timeout_ms` (2 minutes).
pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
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
    #[error("PTY session `{0}` not found")]
    SessionNotFound(String),
    #[error("process `{0}` not found in this session")]
    ProcessNotFound(String),
    #[error("this session already has {0} running processes; stop one with terminal.stop first")]
    ProcessLimit(usize),
    #[error("process `{0}` no longer accepts input")]
    ProcessInputClosed(String),
    #[error("command isolation is required but unavailable on this machine ({0:?}); the command was not run")]
    IsolationUnavailable(IsolationUnavailableReason),
    #[error("the terminal's programs have not read the earlier input; nothing was sent")]
    TooMuchInput,
    #[error("PTY error: {0}")]
    Pty(String),
    #[error("terminal I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl TerminalError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "agent.invalid_input",
            Self::Workspace(err) => err.code(),
            Self::Spawn { .. } => "terminal.spawn_failed",
            Self::SessionNotFound(_) => "terminal.session_not_found",
            Self::ProcessNotFound(_) => "terminal.process_not_found",
            Self::ProcessLimit(_) => "terminal.process_limit",
            Self::ProcessInputClosed(_) => "terminal.process_input_closed",
            Self::IsolationUnavailable(_) => "terminal.isolation_unavailable",
            Self::TooMuchInput => "terminal.too_much_input",
            Self::Pty(_) => "terminal.pty_error",
            Self::Io(_) => "terminal.io",
        }
    }
}

/// Maps a session to the identity that owns its long-running processes, so they stay reachable
/// when a host continues the same work in another session.
pub type ProcessOwnerResolver = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Configuration for the LiliaCode sandboxed terminal plugin.
#[derive(Clone, Serialize, Deserialize)]
pub struct TerminalPluginConfig {
    pub workspace_root: PathBuf,
    pub max_timeout_ms: u64,
    pub max_output_bytes: usize,
    /// Isolation applied to every command unless an isolation resolver is set.
    #[serde(default)]
    pub isolation: CommandIsolation,
    #[serde(skip)]
    isolation_resolver: Option<CommandIsolationResolver>,
    #[serde(skip)]
    process_manager: AgentProcessManager,
    #[serde(skip)]
    process_owner_resolver: Option<ProcessOwnerResolver>,
    #[serde(skip)]
    resolver: Option<Arc<dyn WorkspaceResolver>>,
    #[serde(skip)]
    execution_tracker: TerminalExecutionTracker,
    #[serde(skip)]
    stream_listener: Option<TerminalStreamListener>,
}

impl std::fmt::Debug for TerminalPluginConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalPluginConfig")
            .field("workspace_root", &self.workspace_root)
            .field("max_timeout_ms", &self.max_timeout_ms)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("isolation", &self.isolation)
            .field("has_isolation_resolver", &self.isolation_resolver.is_some())
            .field("has_custom_resolver", &self.resolver.is_some())
            .field("has_stream_listener", &self.stream_listener.is_some())
            .finish()
    }
}

impl PartialEq for TerminalPluginConfig {
    fn eq(&self, other: &Self) -> bool {
        self.workspace_root == other.workspace_root
            && self.max_timeout_ms == other.max_timeout_ms
            && self.max_output_bytes == other.max_output_bytes
            && self.isolation == other.isolation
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
            isolation: CommandIsolation::Off,
            isolation_resolver: None,
            process_owner_resolver: None,
            process_manager: AgentProcessManager::new(),
            resolver: None,
            execution_tracker: TerminalExecutionTracker::new(),
            stream_listener: None,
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

    pub fn with_isolation(mut self, isolation: CommandIsolation) -> Self {
        self.isolation = isolation;
        self
    }

    /// Decides the isolation of each command from the session issuing it, taking precedence over
    /// [`Self::with_isolation`].
    pub fn with_isolation_resolver(mut self, resolver: CommandIsolationResolver) -> Self {
        self.isolation_resolver = Some(resolver);
        self
    }

    pub fn isolation_for(&self, session_id: Option<&str>) -> CommandIsolation {
        self.isolation_resolver
            .as_ref()
            .map_or_else(|| self.isolation.clone(), |resolve| resolve(session_id))
    }

    /// Shares `manager` with the host so it can list and stop the agent's processes.
    pub fn with_process_manager(mut self, manager: AgentProcessManager) -> Self {
        self.process_manager = manager;
        self
    }

    pub fn with_process_owner_resolver(mut self, resolver: ProcessOwnerResolver) -> Self {
        self.process_owner_resolver = Some(resolver);
        self
    }

    pub(crate) fn process_owner(&self, session_id: Option<&str>) -> Option<String> {
        session_id.map(|id| match &self.process_owner_resolver {
            Some(resolve) => resolve(id),
            None => id.to_owned(),
        })
    }

    pub fn process_manager(&self) -> &AgentProcessManager {
        &self.process_manager
    }

    pub fn with_execution_tracker(mut self, tracker: TerminalExecutionTracker) -> Self {
        self.execution_tracker = tracker;
        self
    }

    pub fn execution_tracker(&self) -> TerminalExecutionTracker {
        self.execution_tracker.clone()
    }

    pub fn with_stream_listener(mut self, listener: TerminalStreamListener) -> Self {
        self.stream_listener = Some(listener);
        self
    }

    pub fn stream_listener(&self) -> Option<TerminalStreamListener> {
        self.stream_listener.clone()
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

/// Bounded result returned by [`run_sandboxed_command`], [`run_sandboxed_command_streaming`],
/// and `terminal.exec`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalExecOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    #[serde(default)]
    pub cancelled: bool,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub duration_ms: u64,
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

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

    fn is_pid_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        #[cfg(windows)]
        {
            const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
            const STILL_ACTIVE: u32 = 259;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn OpenProcess(
                    dw_desired_access: u32,
                    b_inherit_handle: i32,
                    dw_process_id: u32,
                ) -> *mut core::ffi::c_void;
                fn GetExitCodeProcess(
                    h_process: *mut core::ffi::c_void,
                    lp_exit_code: *mut u32,
                ) -> i32;
                fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
            }
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if handle.is_null() {
                return false;
            }
            let mut exit_code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
            unsafe {
                CloseHandle(handle);
            }
            ok != 0 && exit_code == STILL_ACTIVE
        }
        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            unsafe { kill(pid as i32, 0) == 0 }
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
    fn only_command_running_tools_are_external_writes_that_need_approval() {
        let (gated, free): (Vec<_>, Vec<_>) = tool_descriptors()
            .into_iter()
            .partition(|tool| tool.requires_approval);
        let names = |tools: &[mutsuki_agent_contracts::AgentToolDescriptor]| {
            tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&gated),
            ["terminal.exec", "terminal.start", "terminal.write"]
        );
        assert_eq!(
            names(&free),
            ["terminal.read", "terminal.stop", "terminal.list"]
        );
        for tool in &gated {
            assert_eq!(tool.side_effect, ToolSideEffect::ExternalWrite);
            assert_eq!(tool.permissions, vec!["process".to_owned()]);
        }
        for tool in &free {
            assert!(tool.side_effect.is_read_only());
        }
        for tool in gated.iter().chain(&free) {
            assert_eq!(
                tool.target_payload_mode,
                ToolTargetPayloadMode::ExecutionRequest
            );
            assert_eq!(tool.target_protocol_id, TERMINAL_TOOL_PROTOCOL);
        }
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
        assert!(!output.cancelled);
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
        assert!(!out.cancelled);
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
        assert!(!out.cancelled);
        assert_eq!(out.exit_code, None);
        assert!(
            out.duration_ms < 5_000,
            "expected prompt termination on timeout, took {}ms",
            out.duration_ms
        );
    }

    #[test]
    fn streaming_emits_chunks_before_command_exits() {
        let root = tempdir().expect("workspace tempdir");
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let config = TerminalPluginConfig::new(root.path()).with_max_timeout_ms(10_000);

        let req = if cfg!(windows) {
            TerminalExecRequest {
                program: "cmd".into(),
                args: vec![
                    "/C".into(),
                    "echo STREAM_FIRST & ping -n 2 127.0.0.1 >nul & echo STREAM_SECOND".into(),
                ],
                cwd: None,
                timeout_ms: None,
                max_output_bytes: None,
            }
        } else {
            TerminalExecRequest {
                program: "sh".into(),
                args: vec![
                    "-c".into(),
                    "echo STREAM_FIRST; sleep 0.5; echo STREAM_SECOND".into(),
                ],
                cwd: None,
                timeout_ms: None,
                max_output_bytes: None,
            }
        };

        let first_seen_at = Arc::new(Mutex::new(None::<Instant>));
        let chunks = Arc::new(Mutex::new(Vec::<TerminalStreamChunk>::new()));
        let first_seen_cb = Arc::clone(&first_seen_at);
        let chunks_cb = Arc::clone(&chunks);
        let cancel = TerminalCancelToken::new();

        let out = run_sandboxed_command_streaming(&sandbox, &config, &req, &cancel, move |chunk| {
            if chunk.text.contains("STREAM_FIRST") {
                let mut slot = first_seen_cb.lock().expect("lock");
                if slot.is_none() {
                    *slot = Some(Instant::now());
                }
            }
            chunks_cb.lock().expect("lock").push(chunk);
        })
        .expect("streaming command succeeds");
        let finished_at = Instant::now();

        assert_eq!(out.exit_code, Some(0));
        assert!(out.stdout.contains("STREAM_FIRST"));
        assert!(out.stdout.contains("STREAM_SECOND"));

        let first_at = first_seen_at
            .lock()
            .expect("lock")
            .expect("STREAM_FIRST chunk must arrive via streaming callback");
        let lead_time = finished_at.saturating_duration_since(first_at);
        assert!(
            lead_time >= Duration::from_millis(150),
            "expected STREAM_FIRST chunk to arrive before process exit, lead_time={lead_time:?}"
        );
        assert!(!chunks.lock().expect("lock").is_empty());
    }

    #[test]
    fn cancel_token_and_execution_tracker_stop_sleeping_command_promptly() {
        let root = tempdir().expect("workspace tempdir");
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let config = TerminalPluginConfig::new(root.path()).with_max_timeout_ms(20_000);
        let tracker = config.execution_tracker();

        let (sleep_prog, sleep_args) = sleep_program_and_args();
        let req = AgentToolExecuteRequest {
            call_id: Some("call-cancel-1".into()),
            name: TERMINAL_EXEC_TOOL_NAME.into(),
            input: json!({ "program": sleep_prog, "args": sleep_args }),
            session_id: Some("sess-cancel-1".into()),
            approval: Some(approval_for_exec(
                "sess-cancel-1",
                "turn-1",
                "call-cancel-1",
                1,
                PermissionDecisionKind::Approved,
            )),
            context: None,
            permission_mode: AgentPermissionMode::Ask,
        };

        let tracker_for_cancel = tracker.clone();
        let canceller = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            while tracker_for_cancel.active_count() == 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(15));
            }
            std::thread::sleep(Duration::from_millis(80));
            tracker_for_cancel.cancel_session("sess-cancel-1")
        });

        let started = Instant::now();
        let raw = execute_tool_request(&sandbox, &config, &req).expect("cancelled exec returns ok");
        let elapsed = started.elapsed();
        let cancelled_count = canceller.join().expect("canceller thread");
        assert_eq!(cancelled_count, 1);

        let out: TerminalExecOutput = serde_json::from_value(raw).expect("decode output");
        assert!(out.cancelled, "expected cancelled=true, got {out:?}");
        assert!(!out.timed_out);
        assert_eq!(out.exit_code, None);
        assert!(
            elapsed < Duration::from_secs(5),
            "expected prompt cancellation, took {elapsed:?}"
        );
        assert_eq!(tracker.active_count(), 0);
    }

    #[test]
    fn os_process_tree_isolation_terminates_grandchild_on_cancel() {
        let root = tempdir().expect("workspace tempdir");
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let config = TerminalPluginConfig::new(root.path()).with_max_timeout_ms(25_000);
        let pid_file = root.path().join("grandchild.pid");

        let req = if cfg!(windows) {
            TerminalExecRequest {
                program: "powershell.exe".into(),
                args: vec![
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    format!(
                        "$p = Start-Process -PassThru -WindowStyle Hidden -FilePath 'ping.exe' -ArgumentList '-n','30','127.0.0.1'; Set-Content -Path '{}' -Value $p.Id -NoNewline; Start-Sleep -Seconds 30",
                        pid_file.display()
                    ),
                ],
                cwd: None,
                timeout_ms: None,
                max_output_bytes: None,
            }
        } else {
            TerminalExecRequest {
                program: "sh".into(),
                args: vec![
                    "-c".into(),
                    format!("sleep 30 & echo $! > '{}'; wait", pid_file.display()),
                ],
                cwd: None,
                timeout_ms: None,
                max_output_bytes: None,
            }
        };

        let cancel = TerminalCancelToken::new();
        let cancel_bg = cancel.clone();
        let pid_file_bg = pid_file.clone();

        let watcher = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(12);
            while Instant::now() < deadline {
                if let Ok(raw) = fs::read_to_string(&pid_file_bg)
                    && let Ok(pid) = raw.trim().parse::<u32>()
                    && pid > 0
                {
                    assert!(
                        is_pid_alive(pid),
                        "grandchild pid {pid} should be alive before cancellation"
                    );
                    cancel_bg.cancel();
                    return Some(pid);
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            cancel_bg.cancel();
            None
        });

        let out = run_sandboxed_command_streaming(&sandbox, &config, &req, &cancel, |_| {})
            .expect("process-tree test execution returns output");
        let grandchild_pid = watcher
            .join()
            .expect("watcher thread")
            .expect("grandchild PID file should have been written");

        assert!(out.cancelled);
        // Wait briefly for OS kernel cleanup after TerminateJobObject / killpg.
        let reap_deadline = Instant::now() + Duration::from_secs(3);
        while is_pid_alive(grandchild_pid) && Instant::now() < reap_deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !is_pid_alive(grandchild_pid),
            "grandchild process {grandchild_pid} survived JobObject/process-group termination!"
        );
    }

    #[cfg(unix)]
    fn in_time<T: Send + 'static>(what: &str, run: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(run()));
        rx.recv_timeout(Duration::from_secs(60)).expect(what)
    }

    /// A terminal whose shell has run `line`. A job in it that opened `alive` for writing holds
    /// the returned file open; `gate` is for the test to let the job go on.
    #[cfg(unix)]
    fn terminal_with_job(
        root: &std::path::Path,
        line: &str,
    ) -> (PtySessionManager, PtyOutputSubscription, std::fs::File) {
        let made = std::process::Command::new("mkfifo")
            .args([root.join("alive"), root.join("gate")])
            .status()
            .expect("make pipes");
        assert!(made.success());
        let manager = PtySessionManager::new();
        let id = manager
            .spawn_session(root, Some("/bin/sh"), 80, 24)
            .expect("spawn interactive PTY session")
            .session_id;
        let sub = manager.subscribe_output(&id).expect("subscribe");
        manager
            .write_input(&id, format!("{line}\n").as_bytes())
            .expect("start the job");
        let alive = root.join("alive");
        let alive = in_time("the job starts", move || std::fs::File::open(alive));
        (manager, sub, alive.expect("open the job's pipe"))
    }

    #[cfg(unix)]
    fn wait_until_gone(mut alive: std::fs::File) {
        in_time("the job is gone", move || {
            std::io::Read::read_to_end(&mut alive, &mut Vec::new())
        })
        .expect("read the job's pipe");
    }

    #[cfg(unix)]
    #[test]
    fn closing_a_terminal_ends_its_background_jobs() {
        let root = tempdir().expect("workspace tempdir");
        let (manager, _sub, alive) =
            terminal_with_job(root.path(), "sh -c 'read x < gate' 5> alive &");
        in_time("the terminal closes", move || manager.close_all());
        wait_until_gone(alive);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_a_terminal_does_not_wait_for_a_program_that_left_its_session() {
        let root = tempdir().expect("workspace tempdir");
        let (manager, _sub, alive) =
            terminal_with_job(root.path(), "setsid sh -c 'exec 5> alive; read x < gate' &");
        in_time("the terminal closes", move || manager.close_all());

        let gate = root.path().join("gate");
        in_time("the program still runs", move || std::fs::write(gate, "\n"))
            .expect("open the gate");
        wait_until_gone(alive);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_shell_that_ended_shows_its_code_while_a_job_still_uses_the_terminal() {
        let root = tempdir().expect("workspace tempdir");
        let (manager, sub, alive) = terminal_with_job(
            root.path(),
            "sh -c 'read x < gate; echo LATE; read x < gate' 5> alive & exit 5",
        );
        let id = manager.list_sessions().remove(0).session_id;
        let next = || sub.recv_timeout(Duration::from_secs(60)).expect("event");
        while next() != (PtyEvent::Ended { exit_code: Some(5) }) {}
        let shown = manager.get_session(&id).expect("session");
        assert_eq!((shown.alive, shown.exit_code), (false, Some(5)));

        let gate = root.path().join("gate");
        in_time("the job still runs", move || std::fs::write(gate, "\n")).expect("open the gate");
        let mut output = String::new();
        while !output.contains("LATE") {
            if let PtyEvent::Output(chunk) = next() {
                output.push_str(&chunk.text);
            }
        }

        in_time("the terminal closes", move || manager.close_all());
        wait_until_gone(alive);
    }

    #[cfg(unix)]
    fn wait_for_text(sub: &PtyOutputSubscription, text: &str) {
        let mut output = String::new();
        while !output.contains(text) {
            let event = sub.recv_timeout(Duration::from_secs(60)).expect("output");
            if let PtyEvent::Output(chunk) = event {
                output.push_str(&chunk.text);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn input_that_is_read_late_arrives_complete_and_in_order() {
        let root = tempdir().expect("workspace tempdir");
        let input: String = (0..150_000).map(|number| format!("{number}\n")).collect();
        let line = format!(
            "sh -c 'exec 5> alive; stty raw -echo; echo RE\"\"ADY; read x < gate; \
             head -c {} > copy; echo DO\"\"NE'",
            input.len()
        );
        let (manager, sub, _alive) = terminal_with_job(root.path(), &line);
        wait_for_text(&sub, "READY");
        let id = manager.list_sessions().remove(0).session_id;

        let sent = input.clone();
        let manager = in_time("the input is taken", move || {
            manager.write_input(&id, sent.as_bytes()).expect("write");
            manager
        });
        let gate = root.path().join("gate");
        in_time("the program reads", move || std::fs::write(gate, "\n")).expect("open the gate");
        wait_for_text(&sub, "DONE");
        let copy = std::fs::read_to_string(root.path().join("copy")).expect("read the copy");
        assert!(copy == input);
        drop(manager);
    }

    /// A program in the foreground that reads nothing, with a large paste waiting for it. Then
    /// `key` is pressed and the shell must take the next command.
    #[cfg(unix)]
    fn press_behind_unread_input(
        key: &'static [u8],
    ) -> (PtySessionManager, PtyOutputSubscription, std::fs::File) {
        let root = tempdir().expect("workspace tempdir");
        let (manager, sub, alive) =
            terminal_with_job(root.path(), "sh -c 'exec 5> alive; read x < gate'");
        let id = manager.list_sessions().remove(0).session_id;
        let manager = in_time("the input is taken", move || {
            let pasted = "echo pasted >> pasted\n".repeat(50_000);
            manager.write_input(&id, pasted.as_bytes()).expect("paste");
            manager.write_input(&id, key).expect("press the key");
            manager
        });
        let id = manager.list_sessions().remove(0).session_id;
        // The shell can discard what comes in before it is back in the foreground.
        let mut output = String::new();
        while !output.contains("AFTER") {
            manager
                .write_input(&id, b"echo AF\"\"TER\n")
                .expect("write");
            while let Ok(PtyEvent::Output(chunk)) = sub.recv_timeout(Duration::from_millis(200)) {
                output.push_str(&chunk.text);
            }
        }
        assert!(!root.path().join("pasted").exists());
        (manager, sub, alive)
    }

    #[cfg(unix)]
    #[test]
    fn keys_that_end_a_program_arrive_although_earlier_input_was_not_read() {
        for key in [b"\x03", b"\x1c"] {
            let (_manager, _sub, alive) = press_behind_unread_input(key);
            wait_until_gone(alive);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_can_be_suspended_although_earlier_input_was_not_read() {
        let (manager, sub, alive) = press_behind_unread_input(b"\x1a");
        let id = manager.list_sessions().remove(0).session_id;
        manager
            .write_input(&id, b"kill -0 %1 && echo STILL\"\"THERE\n")
            .expect("write");
        wait_for_text(&sub, "STILLTHERE");
        in_time("the terminal closes", move || manager.close_all());
        wait_until_gone(alive);
    }

    /// What a program that takes `length` raw bytes gets when `inputs` are written, with `keys`
    /// as arguments for `stty`.
    #[cfg(unix)]
    fn received(keys: &str, inputs: &[&[u8]], length: usize) -> Vec<u8> {
        let root = tempdir().expect("workspace tempdir");
        let line = format!(
            "sh -c 'exec 5> alive; stty -icanon -echo {keys}; echo RE\"\"ADY; read x < gate; \
             head -c {length} > copy; echo DO\"\"NE'"
        );
        let (manager, sub, _alive) = terminal_with_job(root.path(), &line);
        wait_for_text(&sub, "READY");
        let id = manager.list_sessions().remove(0).session_id;
        for input in inputs {
            manager.write_input(&id, input).expect("write");
        }
        let gate = root.path().join("gate");
        in_time("the program reads", move || std::fs::write(gate, "\n")).expect("open the gate");
        wait_for_text(&sub, "DONE");
        std::fs::read(root.path().join("copy")).expect("read the copy")
    }

    #[cfg(unix)]
    #[test]
    fn a_key_that_is_switched_off_discards_nothing() {
        let typed: [&[u8]; 3] = [b"before", b"\x00", b"after"];
        assert_eq!(received("intr undef", &typed, 12), b"before\0after");
        let typed: [&[u8]; 3] = [b"before", b"\xff", b"after"];
        assert_eq!(received("intr undef", &typed, 12), b"before\xffafter");
    }

    #[cfg(unix)]
    #[test]
    fn pasted_control_characters_neither_interrupt_nor_discard() {
        let typed: [&[u8]; 2] = [b"before", b"a\x03b\x1ac\x1cd\x07e"];
        assert_eq!(received("quit ^G", &typed, 11), b"beforeabcde");
        // Also when the program handles the keys itself now, because that can change.
        assert_eq!(received("-isig", &typed, 12), b"beforeabcd\x07e");
        let marked: [&[u8]; 1] = [b"\x1b[200~a\x03b\x1b[201~"];
        assert_eq!(received("-isig", &marked, 15), marked[0]);
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_with_unread_input_takes_a_limited_amount_and_closes() {
        let root = tempdir().expect("workspace tempdir");
        let (manager, _sub, alive) =
            terminal_with_job(root.path(), "sh -c 'exec 5> alive; read x < gate'");
        let id = manager.list_sessions().remove(0).session_id;
        in_time("the terminal closes", move || {
            let megabyte = vec![b'a'; 1024 * 1024];
            let refused = (0..20).find_map(|_| manager.write_input(&id, &megabyte).err());
            assert!(matches!(refused, Some(TerminalError::TooMuchInput)));
            manager.close_session(&id).expect("close");
        });
        wait_until_gone(alive);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn other_programs_get_no_access_to_an_open_terminal() {
        let root = tempdir().expect("workspace tempdir");
        let manager = PtySessionManager::new();
        manager
            .spawn_session(root.path(), Some("/bin/sh"), 80, 24)
            .expect("spawn interactive PTY session");

        let output = std::process::Command::new("ls")
            .args(["-l", "/proc/self/fd"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .expect("list open files");
        let open = String::from_utf8_lossy(&output.stdout);
        assert!(open.contains("/dev/null"), "{open}");
        assert!(!open.contains("ptmx") && !open.contains("/pts/"), "{open}");
    }

    #[test]
    fn pty_session_manager_spawns_interactive_shell_echoes_resizes_and_closes_cleanly() {
        let root = tempdir().expect("workspace tempdir");
        let manager = PtySessionManager::new();

        let info = manager
            .spawn_session(root.path(), None, 80, 24)
            .expect("spawn interactive PTY session");
        assert!(info.alive);
        assert_eq!(info.cols, 80);
        assert_eq!(info.rows, 24);
        assert!(info.pid > 0);
        assert_eq!(manager.list_sessions().len(), 1);

        let sub = manager
            .subscribe_output(&info.session_id)
            .expect("subscribe PTY output");

        // Resize live PTY session and verify updated dimensions.
        manager
            .resize(&info.session_id, 120, 40)
            .expect("resize PTY session");
        let resized = manager
            .get_session(&info.session_id)
            .expect("get resized session");
        assert_eq!((resized.cols, resized.rows), (120, 40));

        // Send interactive command into the PTY and read back echoed output.
        let cmd = if cfg!(windows) {
            b"echo LILIA_PTY_ROUNDTRIP_OK\r\n".as_slice()
        } else {
            b"echo LILIA_PTY_ROUNDTRIP_OK\n".as_slice()
        };
        manager
            .write_input(&info.session_id, cmd)
            .expect("write input to PTY");

        let mut collected = String::new();
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline && !collected.contains("LILIA_PTY_ROUNDTRIP_OK") {
            match sub.recv_timeout(Duration::from_millis(200)) {
                Ok(PtyEvent::Output(chunk)) => collected.push_str(&chunk.text),
                Ok(PtyEvent::Ended { .. }) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            collected.contains("LILIA_PTY_ROUNDTRIP_OK"),
            "expected echoed PTY output, got: {collected:?}"
        );

        let scrollback = manager
            .read_buffer(&info.session_id)
            .expect("read scrollback buffer");
        assert!(
            scrollback.contains("LILIA_PTY_ROUNDTRIP_OK"),
            "scrollback buffer must retain PTY output"
        );

        let shell_pid = info.pid;
        manager
            .close_session(&info.session_id)
            .expect("close PTY session");
        assert!(manager.list_sessions().is_empty());

        let reap_deadline = Instant::now() + Duration::from_secs(3);
        while is_pid_alive(shell_pid) && Instant::now() < reap_deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !is_pid_alive(shell_pid),
            "PTY shell process {shell_pid} must terminate cleanly on close_session"
        );
    }

    #[test]
    fn default_timeouts_support_long_builds_and_windows_cmd_shim_runs() {
        let root = tempdir().expect("workspace tempdir");
        let config = TerminalPluginConfig::new(root.path());
        assert_eq!(config.max_timeout_ms, 600_000);
        assert_eq!(DEFAULT_TIMEOUT_MS, 120_000);

        #[cfg(windows)]
        {
            let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
            let shim_path = root.path().join("hello_shim.cmd");
            fs::write(&shim_path, "@echo off\r\necho SHIM_OK_%1\r\n").expect("write cmd shim");
            let req = TerminalExecRequest {
                program: "hello_shim".into(),
                args: vec!["42".into()],
                cwd: None,
                timeout_ms: Some(10_000),
                max_output_bytes: None,
            };
            // Relative path without extension resolves `.cmd` shim in cwd.
            let rel_req = TerminalExecRequest {
                program: "./hello_shim".into(),
                ..req
            };
            let out = run_sandboxed_command(&sandbox, &config, &rel_req)
                .expect("windows .cmd shim executes cleanly");
            assert_eq!(out.exit_code, Some(0));
            assert!(
                out.stdout.contains("SHIM_OK_42"),
                "expected SHIM_OK_42 in stdout, got: {:?}",
                out.stdout
            );
        }
    }

    #[test]
    fn expanded_secret_blocklist_and_head_tail_truncation_preserve_compiler_errors() {
        let filtered = filter_environment([
            ("PATH", "/usr/bin"),
            ("DATABASE_URL", "postgres://user:pass@localhost/db"),
            ("SSH_AUTH_SOCK", "/tmp/ssh.sock"),
            ("AZURE_CLIENT_SECRET", "az"),
            ("GCP_PROJECT_KEY", "gcp"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/tmp/creds.json"),
            ("MY_PRIVATE_KEY", "-----BEGIN"),
            ("SESSION_COOKIE", "abc"),
            ("NPM_CONFIG_TOKEN", "npm_xxx"),
            ("CARGO_HOME", "/tmp/cargo"),
        ]);
        assert!(filtered.contains_key("PATH"));
        assert!(filtered.contains_key("CARGO_HOME"));
        for secret in [
            "DATABASE_URL",
            "SSH_AUTH_SOCK",
            "AZURE_CLIENT_SECRET",
            "GCP_PROJECT_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "MY_PRIVATE_KEY",
            "SESSION_COOKIE",
            "NPM_CONFIG_TOKEN",
        ] {
            assert!(!filtered.contains_key(secret), "{secret} must be stripped");
        }

        // HEAD + TAIL preservation: a 1024-byte budget preserves both start banner and final error tail!
        let root = tempdir().expect("workspace tempdir");
        let sandbox = WorkspaceSandbox::new(root.path()).expect("sandbox");
        let config = TerminalPluginConfig::new(root.path()).with_max_output_bytes(1024);
        let req = if cfg!(windows) {
            TerminalExecRequest {
                program: "powershell.exe".into(),
                args: vec![
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    "Write-Output 'HEAD_MARKER_START'; 1..200 | ForEach-Object { Write-Output ('padding_line_' + $_ + '_xxxxxxxxxxxxxxxxxxxxxxxx') }; Write-Output 'TAIL_COMPILER_ERROR_E0308'".into(),
                ],
                cwd: None,
                timeout_ms: Some(15_000),
                max_output_bytes: None,
            }
        } else {
            TerminalExecRequest {
                program: "sh".into(),
                args: vec![
                    "-c".into(),
                    "echo HEAD_MARKER_START; i=1; while [ $i -le 200 ]; do echo padding_line_${i}_xxxxxxxxxxxxxxxxxxxxxxxx; i=$((i+1)); done; echo TAIL_COMPILER_ERROR_E0308".into(),
                ],
                cwd: None,
                timeout_ms: Some(15_000),
                max_output_bytes: None,
            }
        };
        let out = run_sandboxed_command(&sandbox, &config, &req).expect("head+tail command runs");
        assert!(out.truncated);
        assert!(out.stdout.len() + out.stderr.len() <= 1024);
        assert!(
            out.stdout.contains("HEAD_MARKER_START"),
            "expected HEAD marker in stdout: {:?}",
            out.stdout
        );
        assert!(
            out.stdout.contains("TAIL_COMPILER_ERROR_E0308"),
            "expected TAIL compiler error in stdout: {:?}",
            out.stdout
        );

        // Confinement rejects parent traversal in `program` and NUL in `args`.
        let traversal = TerminalExecRequest::new("../evil/bin");
        assert!(matches!(
            run_sandboxed_command(&sandbox, &config, &traversal).unwrap_err(),
            TerminalError::Workspace(WorkspaceError::PathEscape { .. })
        ));
        let nul_arg = TerminalExecRequest {
            program: "echo".into(),
            args: vec!["bad\0arg".into()],
            cwd: None,
            timeout_ms: None,
            max_output_bytes: None,
        };
        assert!(matches!(
            run_sandboxed_command(&sandbox, &config, &nul_arg).unwrap_err(),
            TerminalError::InvalidInput(_)
        ));
    }

    #[test]
    fn pty_lists_available_shells_sets_term_and_filters_secrets() {
        let shells = list_available_shells();
        assert!(!shells.is_empty());
        assert!(shells.iter().any(|s| s.available));

        let root = tempdir().expect("workspace tempdir");
        let manager = PtySessionManager::new();
        let preset_id = if cfg!(windows) { "powershell" } else { "sh" };
        let info = manager
            .spawn(root.path(), Some(preset_id), 80, 24)
            .expect("spawn PTY via preset");
        assert!(info.alive);

        let sub = manager
            .subscribe_output(&info.session_id)
            .expect("subscribe");
        let check_cmd = if cfg!(windows) {
            b"Write-Output \"TERM=$env:TERM;COLOR=$env:COLORTERM;UTF8=$([Console]::OutputEncoding.CodePage)\"\r\n".as_slice()
        } else {
            b"echo \"TERM=$TERM;COLOR=$COLORTERM\"\n".as_slice()
        };
        manager
            .write_input(&info.session_id, check_cmd)
            .expect("write env check");

        let mut collected = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !collected.contains("COLOR=truecolor") {
            match sub.recv_timeout(Duration::from_millis(200)) {
                Ok(PtyEvent::Output(chunk)) => collected.push_str(&chunk.text),
                Ok(PtyEvent::Ended { .. }) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            collected.contains("TERM=xterm-256color") && collected.contains("COLOR=truecolor"),
            "expected TERM and COLORTERM in PTY output, got: {collected:?}"
        );
        #[cfg(windows)]
        assert!(
            collected.contains("UTF8=65001"),
            "expected PowerShell UTF-8 codepage 65001 in PTY output, got: {collected:?}"
        );
        manager.close_session(&info.session_id).expect("close");
    }

    #[test]
    fn cancel_session_is_scoped_and_does_not_kill_other_sessions() {
        let root = tempdir().expect("workspace tempdir");
        let tracker = TerminalExecutionTracker::new();
        let config_a = TerminalPluginConfig::new(root.path())
            .with_max_timeout_ms(15_000)
            .with_execution_tracker(tracker.clone());
        let config_b = TerminalPluginConfig::new(root.path())
            .with_max_timeout_ms(15_000)
            .with_execution_tracker(tracker.clone());

        let (sleep_prog, sleep_args) = sleep_program_and_args();
        let (short_prog, short_args) = if cfg!(windows) {
            (
                "ping".to_owned(),
                vec!["-n".to_owned(), "2".to_owned(), "127.0.0.1".to_owned()],
            )
        } else {
            (
                "sh".to_owned(),
                vec!["-c".to_owned(), "sleep 0.4; echo B_OK".to_owned()],
            )
        };

        let root_a = root.path().to_path_buf();
        let root_b = root.path().to_path_buf();
        let handle_a = std::thread::spawn(move || {
            let sandbox = WorkspaceSandbox::new(&root_a).expect("sandbox a");
            let req = AgentToolExecuteRequest {
                call_id: Some("call-a".into()),
                name: TERMINAL_EXEC_TOOL_NAME.into(),
                input: json!({ "program": sleep_prog, "args": sleep_args }),
                session_id: Some("sess-a".into()),
                approval: Some(approval_for_exec(
                    "sess-a",
                    "turn-1",
                    "call-a",
                    1,
                    PermissionDecisionKind::Approved,
                )),
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            };
            let raw = execute_tool_request(&sandbox, &config_a, &req).expect("exec a");
            serde_json::from_value::<TerminalExecOutput>(raw).expect("decode a")
        });

        let handle_b = std::thread::spawn(move || {
            let sandbox = WorkspaceSandbox::new(&root_b).expect("sandbox b");
            let req = AgentToolExecuteRequest {
                call_id: Some("call-b".into()),
                name: TERMINAL_EXEC_TOOL_NAME.into(),
                input: json!({ "program": short_prog, "args": short_args }),
                session_id: Some("sess-b".into()),
                approval: Some(approval_for_exec(
                    "sess-b",
                    "turn-1",
                    "call-b",
                    1,
                    PermissionDecisionKind::Approved,
                )),
                context: None,
                permission_mode: AgentPermissionMode::Ask,
            };
            let raw = execute_tool_request(&sandbox, &config_b, &req).expect("exec b");
            serde_json::from_value::<TerminalExecOutput>(raw).expect("decode b")
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while tracker.active_count() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(tracker.active_count(), 2);

        let cancelled = tracker.cancel_session("sess-a");
        assert_eq!(cancelled, 1);

        let out_a = handle_a.join().expect("join a");
        let out_b = handle_b.join().expect("join b");
        assert!(out_a.cancelled);
        assert!(!out_b.cancelled);
        assert_eq!(out_b.exit_code, Some(0));
    }

    #[test]
    fn relative_program_cannot_escape_sandbox_and_cmd_shim_blocks_metachars() {
        let outer = tempdir().expect("outer");
        let ws = outer.path().join("ws");
        fs::create_dir_all(&ws).expect("create ws");
        let sandbox = WorkspaceSandbox::new(&ws).expect("sandbox");
        let config = TerminalPluginConfig::new(&ws);

        let escape_req = TerminalExecRequest {
            program: "./../evil_bin".into(),
            args: vec![],
            cwd: None,
            timeout_ms: Some(2_000),
            max_output_bytes: None,
        };
        assert!(
            run_sandboxed_command(&sandbox, &config, &escape_req).is_err(),
            "relative program path escaping sandbox must be rejected"
        );

        #[cfg(windows)]
        {
            let shim_path = ws.join("echo_arg.cmd");
            fs::write(&shim_path, "@echo off\r\necho %1\r\n").expect("write shim");
            let unsafe_req = TerminalExecRequest {
                program: "./echo_arg".into(),
                args: vec!["safe & echo INJECTED".into()],
                cwd: None,
                timeout_ms: Some(2_000),
                max_output_bytes: None,
            };
            let err = run_sandboxed_command(&sandbox, &config, &unsafe_req)
                .expect_err(".cmd shim must reject shell metacharacters in args");
            assert!(
                err.to_string().contains("metacharacters") || err.to_string().contains("rejected"),
                "unexpected error: {err}"
            );
        }
    }
}
