use std::sync::Arc;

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
use serde_json::{Value, json};

use crate::runner::run_sandboxed_command;
use crate::{TerminalError, TerminalExecRequest, TerminalPluginConfig};

/// Mutsuki plugin ID for LiliaCode terminal execution tools.
pub const PLUGIN_ID: &str = "lilia.plugin.terminal";
/// Mutsuki runner ID for LiliaCode terminal execution tools.
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.terminal.tools.runner";
/// Mutsuki task protocol handled by the terminal tools runner.
pub const TERMINAL_TOOL_PROTOCOL: &str = "lilia.terminal.tool/execute@1";
/// Tool name exposed by `lilia-plugin-terminal`.
pub const TERMINAL_EXEC_TOOL_NAME: &str = "terminal.exec";

/// Protocol marker for executing sandboxed terminal commands.
#[derive(Clone, Debug)]
pub struct TerminalToolProtocol;

impl SdkProtocol for TerminalToolProtocol {
    const PROTOCOL_ID: &'static str = TERMINAL_TOOL_PROTOCOL;
}

impl ProtocolSpec for TerminalToolProtocol {}

/// Returns the Mutsuki tool descriptors exposed by `lilia-plugin-terminal`.
pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {
    let mut descriptor = ToolBuilder::for_protocol::<TerminalToolProtocol>(
        TERMINAL_EXEC_TOOL_NAME,
        "Execute a direct program and arguments inside the workspace sandbox with filtered environment, timeout, and bounded output (requires approval)",
    )
    .input_schema(json!({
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
    }))
    .side_effect(ToolSideEffect::ExternalWrite)
    .requires_approval(true)
    .permission("process")
    .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    vec![descriptor]
}

/// Builds the Mutsuki `PluginBuilder` hosting the terminal tools runner.
pub fn tools_plugin(config: TerminalPluginConfig) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<TerminalToolProtocol>()
        .runner(Box::new(TerminalToolRunner::new(config)))
}

/// Mutsuki [`Runner`] executing `terminal.exec` requests inside a [`WorkspaceSandbox`].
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

/// Executes a single [`AgentToolExecuteRequest`] against `sandbox` and `config`.
pub fn execute_tool_request(
    sandbox: &WorkspaceSandbox,
    config: &TerminalPluginConfig,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    if request.name != TERMINAL_EXEC_TOOL_NAME {
        return Err(AgentError::not_found(format!(
            "unknown terminal tool `{}`",
            request.name
        )));
    }
    validate_exec_approval(request)?;

    if !request.input.is_object() {
        return Err(AgentError::invalid_input(
            "tool input must be a JSON object",
        ));
    }
    let exec_request: TerminalExecRequest = serde_json::from_value(request.input.clone())
        .map_err(|err| AgentError::invalid_input(format!("invalid terminal.exec input: {err}")))?;

    let output =
        run_sandboxed_command(sandbox, config, &exec_request).map_err(terminal_to_agent_error)?;
    serde_json::to_value(output).map_err(|err| AgentError::invalid_input(err.to_string()))
}

fn validate_exec_approval(execution: &AgentToolExecuteRequest) -> AgentResult<()> {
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
            "approval request does not match terminal.exec",
        ));
    }
    let call_id = execution.call_id.as_deref().ok_or_else(|| {
        AgentError::new(
            "agent.approval.invalid_binding",
            "terminal.exec requires a non-empty call_id bound to approval",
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
