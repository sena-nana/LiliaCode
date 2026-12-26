use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lilia_plugin_workspace::{StaticWorkspaceResolver, WorkspaceResolver, WorkspaceSandbox};
use mutsuki_agent_contracts::{
    AgentError, AgentPermissionMode, AgentResult, AgentToolDescriptor, AgentToolExecuteRequest,
    PermissionDecisionKind, ToolSideEffect, ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    ToolBuilder, orchestration_runner, result_event, runtime_failure, task_payload,
    unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::runner::{TerminalCancelToken, TerminalStreamChunk, run_isolated_command_streaming};
use crate::{MAX_PROCESS_WAIT_MS, TerminalError, TerminalPluginConfig};

/// Mutsuki plugin ID for LiliaCode terminal execution tools.
pub const PLUGIN_ID: &str = "lilia.plugin.terminal";
/// Mutsuki runner ID for LiliaCode terminal execution tools.
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.terminal.tools.runner";
/// Mutsuki task protocol handled by the terminal tools runner.
pub const TERMINAL_TOOL_PROTOCOL: &str = "lilia.terminal.tool/execute@1";
/// Runs a command to completion.
pub const TERMINAL_EXEC_TOOL_NAME: &str = "terminal.exec";
/// Starts a long-running process.
pub const TERMINAL_START_TOOL_NAME: &str = "terminal.start";
/// Reads new output of a started process.
pub const TERMINAL_READ_TOOL_NAME: &str = "terminal.read";
/// Sends input to a started process.
pub const TERMINAL_WRITE_TOOL_NAME: &str = "terminal.write";
/// Kills a started process tree.
pub const TERMINAL_STOP_TOOL_NAME: &str = "terminal.stop";
/// Lists the session's started processes.
pub const TERMINAL_LIST_TOOL_NAME: &str = "terminal.list";

/// Callback invoked for each incremental stdout/stderr chunk emitted by an executing
/// `terminal.exec` call: `(session_id, call_id, chunk)`.
pub type TerminalStreamListener =
    Arc<dyn Fn(Option<&str>, Option<&str>, TerminalStreamChunk) + Send + Sync>;

#[derive(Clone, Debug)]
struct TrackedExecution {
    id: u64,
    session_id: Option<String>,
    call_id: Option<String>,
    token: TerminalCancelToken,
}

/// Shared registry of in-flight `terminal.exec` invocations allowing immediate cancellation
/// by `session_id` or `call_id` from harness/UI callers.
#[derive(Clone, Debug, Default)]
pub struct TerminalExecutionTracker {
    next_id: Arc<AtomicU64>,
    active: Arc<Mutex<Vec<TrackedExecution>>>,
}

impl TerminalExecutionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an in-flight execution and returns an RAII guard that unregisters it on drop.
    pub fn register(
        &self,
        session_id: Option<&str>,
        call_id: Option<&str>,
        token: TerminalCancelToken,
    ) -> ActiveExecutionGuard {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut list) = self.active.lock() {
            list.push(TrackedExecution {
                id,
                session_id: session_id.map(str::to_owned),
                call_id: call_id.map(str::to_owned),
                token,
            });
        }
        ActiveExecutionGuard {
            id,
            active: Arc::clone(&self.active),
        }
    }

    /// Cancels any active `terminal.exec` invocation matching `call_id`.
    pub fn cancel_call(&self, call_id: &str) -> bool {
        let target = call_id.trim();
        if target.is_empty() {
            return false;
        }
        let tokens: Vec<TerminalCancelToken> = self
            .active
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|entry| entry.call_id.as_deref() == Some(target))
                    .map(|entry| entry.token.clone())
                    .collect()
            })
            .unwrap_or_default();
        let matched = !tokens.is_empty();
        for token in tokens {
            token.cancel();
        }
        matched
    }

    /// Cancels all active `terminal.exec` invocations belonging to `session_id`.
    pub fn cancel_session(&self, session_id: &str) -> usize {
        let target = session_id.trim();
        if target.is_empty() {
            return 0;
        }
        let tokens: Vec<TerminalCancelToken> = self
            .active
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|entry| entry.session_id.as_deref() == Some(target))
                    .map(|entry| entry.token.clone())
                    .collect()
            })
            .unwrap_or_default();
        let count = tokens.len();
        for token in tokens {
            token.cancel();
        }
        count
    }

    /// Cancels all currently running `terminal.exec` invocations.
    pub fn cancel_all(&self) -> usize {
        let tokens: Vec<TerminalCancelToken> = self
            .active
            .lock()
            .map(|list| list.iter().map(|entry| entry.token.clone()).collect())
            .unwrap_or_default();
        let count = tokens.len();
        for token in tokens {
            token.cancel();
        }
        count
    }

    /// Returns the number of currently tracked active executions.
    pub fn active_count(&self) -> usize {
        self.active.lock().map(|list| list.len()).unwrap_or(0)
    }
}

/// RAII guard removing a tracked execution entry when a `terminal.exec` call finishes.
#[derive(Debug)]
pub struct ActiveExecutionGuard {
    id: u64,
    active: Arc<Mutex<Vec<TrackedExecution>>>,
}

impl Drop for ActiveExecutionGuard {
    fn drop(&mut self) {
        if let Ok(mut list) = self.active.lock() {
            list.retain(|entry| entry.id != self.id);
        }
    }
}

/// Protocol marker for executing sandboxed terminal commands.
#[derive(Clone, Debug)]
pub struct TerminalToolProtocol;

impl SdkProtocol for TerminalToolProtocol {
    const PROTOCOL_ID: &'static str = TERMINAL_TOOL_PROTOCOL;
}

impl ProtocolSpec for TerminalToolProtocol {}

/// Returns the Mutsuki tool descriptors exposed by `lilia-plugin-terminal`.
pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {
    vec![
        descriptor(
            TERMINAL_EXEC_TOOL_NAME,
            "Run build, test, git, or verification commands inside the workspace sandbox with process-tree isolation and timeout (requires approval; prefer dedicated workspace.* and coding.* tools for reading, searching, and editing files).",
            json!({
                "type": "object",
                "required": ["program"],
                "properties": {
                    "program": { "type": "string" },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "cwd": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 1 },
                    "max_output_bytes": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        descriptor(
            TERMINAL_START_TOOL_NAME,
            "Start a long-running process such as a dev server, watcher, or interactive shell and keep it running across turns (requires approval). Returns a process_id with the first output; follow up with terminal.read, terminal.write, and terminal.stop. For a reusable shell, start `bash` or `sh` and send commands with terminal.write. Use terminal.exec for commands that finish on their own.",
            json!({
                "type": "object",
                "required": ["program"],
                "properties": {
                    "program": { "type": "string" },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "cwd": { "type": "string" },
                    "label": {
                        "type": "string",
                        "description": "Short name shown when processes are listed."
                    },
                    "wait_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_PROCESS_WAIT_MS,
                        "description": "How long to wait for first output or exit. Default 1000."
                    },
                    "max_output_bytes": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        descriptor(
            TERMINAL_READ_TOOL_NAME,
            "Read output a started process produced since the previous read, and whether it is still running. With wait_ms the call returns as soon as new output or the exit arrives.",
            json!({
                "type": "object",
                "required": ["process_id"],
                "properties": {
                    "process_id": { "type": "string" },
                    "wait_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_PROCESS_WAIT_MS,
                        "description": "How long to wait for new output or exit. Default 0."
                    },
                    "cursor": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Output position to read again from; 0 is the beginning. Omit to continue after the previous read."
                    },
                    "max_output_bytes": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        descriptor(
            TERMINAL_WRITE_TOOL_NAME,
            "Send text to the standard input of a started process (requires approval). End a command with a newline to submit it, then use terminal.read for the response.",
            json!({
                "type": "object",
                "required": ["process_id"],
                "properties": {
                    "process_id": { "type": "string" },
                    "text": { "type": "string" },
                    "close_stdin": {
                        "type": "boolean",
                        "description": "Close standard input after sending the text."
                    }
                },
                "additionalProperties": false
            }),
        ),
        descriptor(
            TERMINAL_STOP_TOOL_NAME,
            "Stop a process started with terminal.start together with everything it spawned, and return its remaining output.",
            json!({
                "type": "object",
                "required": ["process_id"],
                "properties": { "process_id": { "type": "string" } },
                "additionalProperties": false
            }),
        ),
        descriptor(
            TERMINAL_LIST_TOOL_NAME,
            "List the processes started with terminal.start in this session.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
    ]
}

fn descriptor(name: &str, description: &str, input_schema: Value) -> AgentToolDescriptor {
    let builder = ToolBuilder::for_protocol::<TerminalToolProtocol>(name, description)
        .input_schema(input_schema);
    let mut descriptor = if runs_commands(name) {
        builder
            .side_effect(ToolSideEffect::ExternalWrite)
            .requires_approval(true)
            .permission("process")
    } else {
        builder
            .side_effect(ToolSideEffect::None)
            .requires_approval(false)
    }
    .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

/// Tools that make the machine execute something the agent chose, as opposed to observing or
/// ending processes the session already owns.
fn runs_commands(tool: &str) -> bool {
    matches!(
        tool,
        TERMINAL_EXEC_TOOL_NAME | TERMINAL_START_TOOL_NAME | TERMINAL_WRITE_TOOL_NAME
    )
}

/// Builds the Mutsuki `PluginBuilder` hosting the terminal tools runner.
pub fn tools_plugin(config: TerminalPluginConfig) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<TerminalToolProtocol>()
        .runner(Box::new(TerminalToolRunner::new(config)))
}

/// Mutsuki [`Runner`] executing terminal tool requests inside a [`WorkspaceSandbox`].
#[derive(Clone)]
pub struct TerminalToolRunner {
    descriptor: RunnerDescriptor,
    config: TerminalPluginConfig,
    resolver: Arc<dyn WorkspaceResolver>,
}

impl TerminalToolRunner {
    /// Creates a terminal tool runner bound to `config.workspace_root` or `config.resolver()`.
    pub fn new(config: TerminalPluginConfig) -> Self {
        let resolver = config.resolver();
        Self::from_parts(config, resolver)
    }

    /// Creates a terminal tool runner using an already initialized [`WorkspaceSandbox`].
    pub fn with_sandbox(sandbox: WorkspaceSandbox, config: TerminalPluginConfig) -> Self {
        let resolver = Arc::new(StaticWorkspaceResolver::new(
            sandbox.root(),
            sandbox.max_read_bytes(),
        ));
        Self::from_parts(config, resolver)
    }

    /// Returns the shared execution tracker for cancelling in-flight commands by `session_id` or `call_id`.
    pub fn execution_tracker(&self) -> TerminalExecutionTracker {
        self.config.execution_tracker()
    }

    /// Cancels all in-flight `terminal.exec` commands for `session_id`.
    pub fn cancel_session(&self, session_id: &str) -> usize {
        self.config.execution_tracker().cancel_session(session_id)
    }

    /// Cancels an in-flight `terminal.exec` command matching `call_id`.
    pub fn cancel_call(&self, call_id: &str) -> bool {
        self.config.execution_tracker().cancel_call(call_id)
    }

    fn from_parts(config: TerminalPluginConfig, resolver: Arc<dyn WorkspaceResolver>) -> Self {
        let descriptor = orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID)
            .accepts::<TerminalToolProtocol>()
            .build();
        Self {
            descriptor,
            config,
            resolver,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != TERMINAL_TOOL_PROTOCOL {
            return Err(unsupported_protocol(PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(PLUGIN_ID, task)?;
        let sandbox = self
            .resolver
            .resolve_workspace(request.session_id.as_deref())
            .map_err(|err| {
                runtime_failure(
                    PLUGIN_ID,
                    &task.task_id,
                    AgentError::provider_unavailable(err.to_string()),
                )
            })?;
        let output = execute_tool_request(&sandbox, &self.config, &request)
            .map_err(|err| runtime_failure(PLUGIN_ID, &task.task_id, err))?;
        result_event(task.task_id.clone(), "lilia.terminal.tool.executed", output)
    }
}

impl Runner for TerminalToolRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}

/// Executes a single [`AgentToolExecuteRequest`] against `sandbox` and `config`, registering
/// an active cancellation token in `config.execution_tracker()` and forwarding live chunks to
/// `config.stream_listener()` if configured.
pub fn execute_tool_request(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    let cancel = TerminalCancelToken::new();
    let listener = config.stream_listener();
    let session_id = request.session_id.clone();
    let call_id = request.call_id.clone();
    execute_tool_request_with_cancel(sandbox, config, request, &cancel, move |chunk| {
        if let Some(cb) = &listener {
            cb(session_id.as_deref(), call_id.as_deref(), chunk);
        }
    })
}

/// Executes a single [`AgentToolExecuteRequest`] with an explicit [`TerminalCancelToken`] and
/// live chunk callback, while also registering the token in `config.execution_tracker()`.
pub fn execute_tool_request_with_cancel<F>(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &AgentToolExecuteRequest,
    cancel: &TerminalCancelToken,
    on_chunk: F,
) -> AgentResult<Value>
where
    F: FnMut(TerminalStreamChunk) + Send + 'static,
{
    let tool = request.name.as_str();
    if runs_commands(tool) {
        validate_command_approval(request)?;
    }
    if !request.input.is_object() {
        return Err(AgentError::invalid_input(
            "tool input must be a JSON object",
        ));
    }

    let session_id = request.session_id.as_deref();
    let _guard =
        config
            .execution_tracker()
            .register(session_id, request.call_id.as_deref(), cancel.clone());
    let processes = config.process_manager();
    let owner = config.process_owner(session_id);
    let owner = owner.as_deref();
    match tool {
        TERMINAL_EXEC_TOOL_NAME => to_tool_output(run_isolated_command_streaming(
            sandbox,
            config,
            &parse_input(request)?,
            &config.isolation_for(session_id),
            cancel,
            on_chunk,
        )),
        TERMINAL_START_TOOL_NAME => to_tool_output(processes.start(
            sandbox,
            config,
            &config.isolation_for(session_id),
            owner,
            parse_input(request)?,
            cancel,
        )),
        TERMINAL_READ_TOOL_NAME => {
            to_tool_output(processes.read(config, owner, &parse_input(request)?, cancel))
        }
        TERMINAL_WRITE_TOOL_NAME => {
            to_tool_output(processes.write(owner, &parse_input(request)?, cancel))
        }
        TERMINAL_STOP_TOOL_NAME => {
            to_tool_output(processes.stop(config, owner, &parse_input(request)?))
        }
        TERMINAL_LIST_TOOL_NAME => Ok(json!({ "processes": processes.list(owner) })),
        _ => Err(AgentError::not_found(format!(
            "unknown terminal tool `{tool}`"
        ))),
    }
}

fn parse_input<T: DeserializeOwned>(request: &AgentToolExecuteRequest) -> AgentResult<T> {
    serde_json::from_value(request.input.clone())
        .map_err(|err| AgentError::invalid_input(format!("invalid {} input: {err}", request.name)))
}

fn to_tool_output(result: Result<impl Serialize, TerminalError>) -> AgentResult<Value> {
    let output = result.map_err(terminal_to_agent_error)?;
    serde_json::to_value(output).map_err(|err| AgentError::invalid_input(err.to_string()))
}

fn validate_command_approval(execution: &AgentToolExecuteRequest) -> AgentResult<()> {
    if execution.permission_mode == AgentPermissionMode::ReadOnly {
        return Err(AgentError::new(
            "agent.permission.read_only",
            format!("tool `{}` is blocked by read-only policy", execution.name),
        ));
    }
    let approval = execution.approval.as_ref().ok_or_else(|| {
        AgentError::new(
            "agent.approval_required",
            format!("tool `{}` requires explicit approval", execution.name),
        )
    })?;
    let req = &approval.request;
    let dec = &approval.decision;
    if dec.decision != PermissionDecisionKind::Approved {
        return Err(AgentError::new(
            "agent.permission.denied",
            format!(
                "tool `{}` approval decision is `{:?}`, expected Approved",
                execution.name, dec.decision
            ),
        ));
    }
    if req.session_id.trim().is_empty() || req.action_id.trim().is_empty() {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval request must specify non-empty session_id and action_id",
        ));
    }
    if req.tool != execution.name || req.side_effect != ToolSideEffect::ExternalWrite {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            format!("approval request does not match {}", execution.name),
        ));
    }
    let call_id = execution.call_id.as_deref().ok_or_else(|| {
        AgentError::new(
            "agent.approval.invalid_binding",
            format!(
                "{} requires a non-empty call_id bound to approval",
                execution.name
            ),
        )
    })?;
    if call_id.trim().is_empty() || req.action_id != call_id {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval action_id does not match tool call_id",
        ));
    }
    if let Some(session_id) = execution.session_id.as_deref()
        && (session_id.trim().is_empty() || req.session_id != session_id)
    {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval session_id does not match tool session_id",
        ));
    }
    if dec.session_id != req.session_id
        || dec.turn_id != req.turn_id
        || dec.action_id != req.action_id
        || dec.version != req.version
    {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "approval decision must bind session, turn, action, and version",
        ));
    }
    Ok(())
}

fn terminal_to_agent_error(error: TerminalError) -> AgentError {
    AgentError::new(error.code(), error.to_string())
}
