use std::sync::Arc;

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

use crate::manager::McpManager;
use crate::protocol::McpToolDefinition;

/// Mutsuki plugin ID for LiliaCode MCP bridged tools.
pub const PLUGIN_ID: &str = "lilia.plugin.mcp";
/// Mutsuki runner ID for LiliaCode MCP bridged tools.
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.mcp.tools.runner";
/// Mutsuki task protocol handled by the MCP tools runner.
pub const MCP_TOOL_PROTOCOL: &str = "lilia.mcp.tool/execute@1";

/// Protocol marker for executing MCP tools through Mutsuki.
#[derive(Clone, Debug)]
pub struct McpToolProtocol;

impl SdkProtocol for McpToolProtocol {
    const PROTOCOL_ID: &'static str = MCP_TOOL_PROTOCOL;
}

impl ProtocolSpec for McpToolProtocol {}

/// Formats a canonical MCP tool name as `mcp.<server>.<tool>`.
pub fn format_mcp_tool_name(server_name: &str, tool_name: &str) -> String {
    format!("mcp.{server_name}.{tool_name}")
}

/// Parses a canonical MCP tool name `mcp.<server>.<tool>` into `(server, tool)`.
pub fn parse_mcp_tool_name(namespaced: &str) -> Option<(&str, &str)> {
    let rest = namespaced.strip_prefix("mcp.")?;
    let (server, tool) = rest.split_once('.')?;
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((server, tool))
}

/// Builds a Mutsuki [`AgentToolDescriptor`] for a discovered MCP tool.
pub fn descriptor_for_mcp_tool(
    server_name: &str,
    tool: &McpToolDefinition,
    requires_approval: bool,
) -> AgentToolDescriptor {
    let full_name = format_mcp_tool_name(server_name, &tool.name);
    let description = tool
        .description
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(|d| format!("[MCP:{server_name}] {d}"))
        .unwrap_or_else(|| {
            format!(
                "MCP tool `{}` provided by server `{server_name}`",
                tool.name
            )
        });
    let schema = if tool.input_schema.is_object() {
        tool.input_schema.clone()
    } else {
        json!({ "type": "object", "properties": {} })
    };
    let mut descriptor = ToolBuilder::for_protocol::<McpToolProtocol>(&full_name, &description)
        .input_schema(schema)
        .side_effect(ToolSideEffect::ExternalWrite)
        .requires_approval(requires_approval)
        .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

/// Returns Mutsuki tool descriptors for all currently connected MCP servers in `manager`.
pub fn tool_descriptors(manager: &McpManager) -> Vec<AgentToolDescriptor> {
    manager.tool_descriptors()
}

/// Builds the Mutsuki `PluginBuilder` hosting the MCP tools bridge runner.
pub fn tools_plugin(manager: Arc<McpManager>) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<McpToolProtocol>()
        .runner(Box::new(McpToolRunner::new(manager)))
}

/// Mutsuki [`Runner`] dispatching `mcp.<server>.<tool>` tool executions via [`McpManager`].
pub struct McpToolRunner {
    descriptor: RunnerDescriptor,
    manager: Arc<McpManager>,
}

impl McpToolRunner {
    pub fn new(manager: Arc<McpManager>) -> Self {
        let descriptor = orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID)
            .accepts::<McpToolProtocol>()
            .build();
        Self {
            descriptor,
            manager,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != MCP_TOOL_PROTOCOL {
            return Err(unsupported_protocol(PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(PLUGIN_ID, task)?;
        let output = execute_tool_request(&self.manager, &request)
            .map_err(|err| runtime_failure(PLUGIN_ID, &task.task_id, err))?;
        result_event(task.task_id.clone(), "lilia.mcp.tool.executed", output)
    }
}

impl Runner for McpToolRunner {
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

/// Executes a single Mutsuki [`AgentToolExecuteRequest`] for `mcp.<server>.<tool>`.
pub fn execute_tool_request(
    manager: &McpManager,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    let (server, tool) = parse_mcp_tool_name(&request.name).ok_or_else(|| {
        AgentError::not_found(format!(
            "unknown MCP tool `{}` (expected `mcp.<server>.<tool>`)",
            request.name
        ))
    })?;

    if request.permission_mode == AgentPermissionMode::ReadOnly {
        return Err(AgentError::new(
            "agent.permission.read_only",
            format!("MCP tool `{}` is blocked by read-only policy", request.name),
        ));
    }

    let requires_approval = manager
        .tool_requires_approval(&request.name)
        .map_err(|err| AgentError::new(err.code(), err.to_string()))?;
    if requires_approval {
        validate_external_write_approval(request)?;
    }

    let arguments = if request.input.is_null() {
        json!({})
    } else if request.input.is_object() {
        request.input.clone()
    } else {
        return Err(AgentError::invalid_input(
            "MCP tool input must be a JSON object",
        ));
    };

    let result = manager
        .call_namespaced_tool(&request.name, arguments)
        .map_err(|err| AgentError::new(err.code(), err.to_string()))?;
    let text = result.joined_text();

    Ok(json!({
        "server": server,
        "tool": tool,
        "is_error": result.is_error,
        "text": text,
        "content": result.content,
        "structured_content": result.structured_content,
    }))
}

fn validate_external_write_approval(execution: &AgentToolExecuteRequest) -> AgentResult<()> {
    let approval = execution.approval.as_ref().ok_or_else(|| {
        AgentError::new(
            "agent.approval_required",
            format!("MCP tool `{}` requires explicit approval", execution.name),
        )
    })?;
    let req = &approval.request;
    let dec = &approval.decision;
    if dec.decision != PermissionDecisionKind::Approved {
        return Err(AgentError::new(
            "agent.permission.denied",
            format!(
                "MCP tool `{}` approval decision is `{:?}`, expected Approved",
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
            format!(
                "approval request does not match MCP tool `{}` (ExternalWrite)",
                execution.name
            ),
        ));
    }
    if let Some(call_id) = execution.call_id.as_deref()
        && (call_id.trim().is_empty() || req.action_id != call_id)
    {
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
