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

use crate::callers::calling_for;
use crate::manager::McpManager;
use crate::protocol::McpToolDefinition;

/// Mutsuki plugin ID for LiliaCode MCP bridged tools.
pub const PLUGIN_ID: &str = "lilia.plugin.mcp";
/// Mutsuki runner ID for LiliaCode MCP bridged tools.
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.mcp.tools.runner";
/// Mutsuki task protocol handled by the MCP tools runner.
pub const MCP_TOOL_PROTOCOL: &str = "lilia.mcp.tool/execute@1";
/// Built-in read-only MCP meta-tool name for `resources/read`.
pub const TOOL_READ_RESOURCE: &str = "mcp.read_resource";
/// Built-in read-only MCP meta-tool name for `prompts/get`.
pub const TOOL_GET_PROMPT: &str = "mcp.get_prompt";
/// Built-in read-only MCP meta-tool name for `resources/list`.
pub const TOOL_LIST_RESOURCES: &str = "mcp.list_resources";
/// Built-in read-only MCP meta-tool name for `prompts/list`.
pub const TOOL_LIST_PROMPTS: &str = "mcp.list_prompts";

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

/// Classifies an MCP tool's side effect, respecting MCP `annotations.readOnlyHint == true`.
pub fn tool_side_effect(tool: &McpToolDefinition) -> ToolSideEffect {
    if tool
        .annotations
        .as_ref()
        .and_then(|annotations| annotations.get("readOnlyHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        ToolSideEffect::ExternalRead
    } else {
        ToolSideEffect::ExternalWrite
    }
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
    let side_effect = tool_side_effect(tool);
    let effective_requires_approval =
        requires_approval && side_effect != ToolSideEffect::ExternalRead;
    let mut descriptor = ToolBuilder::for_protocol::<McpToolProtocol>(&full_name, &description)
        .input_schema(schema)
        .side_effect(side_effect)
        .requires_approval(effective_requires_approval)
        .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

/// Returns Mutsuki descriptors for the built-in read-only MCP meta-tools
/// (`mcp.read_resource` and `mcp.get_prompt`).
pub fn builtin_tool_descriptors() -> Vec<AgentToolDescriptor> {
    let mut read_resource = ToolBuilder::for_protocol::<McpToolProtocol>(
        TOOL_READ_RESOURCE,
        "Read an MCP resource (`resources/read`) from a connected MCP server by server name and URI.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["server", "uri"],
        "properties": {
            "server": {
                "type": "string",
                "description": "Connected MCP server name."
            },
            "uri": {
                "type": "string",
                "description": "Resource URI to read from the MCP server."
            }
        }
    }))
    .side_effect(ToolSideEffect::ExternalRead)
    .requires_approval(false)
    .build();
    read_resource.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;

    let mut get_prompt = ToolBuilder::for_protocol::<McpToolProtocol>(
        TOOL_GET_PROMPT,
        "Fetch a rendered MCP prompt (`prompts/get`) from a connected MCP server by name and optional arguments.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["server", "name"],
        "properties": {
            "server": {
                "type": "string",
                "description": "Connected MCP server name."
            },
            "name": {
                "type": "string",
                "description": "Prompt name to retrieve from the MCP server."
            },
            "arguments": {
                "type": "object",
                "description": "Optional arguments passed to the MCP prompt template."
            }
        }
    }))
    .side_effect(ToolSideEffect::ExternalRead)
    .requires_approval(false)
    .build();
    get_prompt.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;

    let mut list_resources = ToolBuilder::for_protocol::<McpToolProtocol>(
        TOOL_LIST_RESOURCES,
        "List available MCP resources (`resources/list`) from a connected MCP server by server name.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["server"],
        "properties": {
            "server": {
                "type": "string",
                "description": "Connected MCP server name."
            }
        }
    }))
    .side_effect(ToolSideEffect::ExternalRead)
    .requires_approval(false)
    .build();
    list_resources.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;

    let mut list_prompts = ToolBuilder::for_protocol::<McpToolProtocol>(
        TOOL_LIST_PROMPTS,
        "List available MCP prompts (`prompts/list`) from a connected MCP server by server name.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["server"],
        "properties": {
            "server": {
                "type": "string",
                "description": "Connected MCP server name."
            }
        }
    }))
    .side_effect(ToolSideEffect::ExternalRead)
    .requires_approval(false)
    .build();
    list_prompts.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;

    vec![read_resource, get_prompt, list_resources, list_prompts]
}

/// Returns Mutsuki tool descriptors for all currently connected MCP servers in `manager`.
pub fn tool_descriptors(manager: &McpManager) -> Vec<AgentToolDescriptor> {
    manager.tool_descriptors()
}

/// Finds the servers that belong to a session.
pub type McpManagerLookup = Arc<dyn Fn(Option<&str>) -> Option<Arc<McpManager>> + Send + Sync>;

/// Builds the Mutsuki `PluginBuilder` hosting the MCP tools bridge runner.
pub fn tools_plugin(managers: McpManagerLookup) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<McpToolProtocol>()
        .runner(Box::new(McpToolRunner::new(managers)))
}

/// Mutsuki [`Runner`] dispatching `mcp.<server>.<tool>` tool executions to the [`McpManager`] of the calling session.
#[derive(Clone)]
pub struct McpToolRunner {
    descriptor: RunnerDescriptor,
    managers: McpManagerLookup,
}

impl McpToolRunner {
    pub fn new(managers: McpManagerLookup) -> Self {
        let descriptor = orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID)
            .accepts::<McpToolProtocol>()
            .build();
        Self {
            descriptor,
            managers,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != MCP_TOOL_PROTOCOL {
            return Err(unsupported_protocol(PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(PLUGIN_ID, task)?;
        let output = (self.managers)(request.session_id.as_deref())
            .ok_or_else(|| {
                AgentError::not_found(format!("no MCP server provides `{}` here", request.name))
            })
            .and_then(|manager| execute_tool_request(&manager, &request))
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

/// Executes a single Mutsuki [`AgentToolExecuteRequest`] for `mcp.<server>.<tool>`
/// or the built-in read-only meta-tools `mcp.read_resource` / `mcp.get_prompt`.
pub fn execute_tool_request(
    manager: &McpManager,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    calling_for(request.session_id.as_deref(), || execute(manager, request))
}

fn execute(manager: &McpManager, request: &AgentToolExecuteRequest) -> AgentResult<Value> {
    if request.name == TOOL_READ_RESOURCE {
        return execute_read_resource(manager, &request.input);
    }
    if request.name == TOOL_GET_PROMPT {
        return execute_get_prompt(manager, &request.input);
    }
    if request.name == TOOL_LIST_RESOURCES {
        return execute_list_resources(manager, &request.input);
    }
    if request.name == TOOL_LIST_PROMPTS {
        return execute_list_prompts(manager, &request.input);
    }

    let (server, tool) = parse_mcp_tool_name(&request.name).ok_or_else(|| {
        AgentError::not_found(format!(
            "unknown MCP tool `{}` (expected `mcp.<server>.<tool>`)",
            request.name
        ))
    })?;

    let side_effect = manager
        .tool_side_effect(&request.name)
        .map_err(|err| AgentError::new(err.code(), err.to_string()))?;

    if request.permission_mode == AgentPermissionMode::ReadOnly
        && side_effect != ToolSideEffect::ExternalRead
    {
        return Err(AgentError::new(
            "agent.permission.read_only",
            format!("MCP tool `{}` is blocked by read-only policy", request.name),
        ));
    }

    let requires_approval = manager
        .tool_requires_approval(&request.name)
        .map_err(|err| AgentError::new(err.code(), err.to_string()))?;
    if requires_approval {
        validate_mcp_approval(request, side_effect)?;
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

fn execute_read_resource(manager: &McpManager, input: &Value) -> AgentResult<Value> {
    let obj = input.as_object().ok_or_else(|| {
        AgentError::invalid_input("mcp.read_resource input must be a JSON object")
    })?;
    let server = obj
        .get("server")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::invalid_input("mcp.read_resource requires a non-empty `server` string")
        })?;
    let uri = obj
        .get("uri")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::invalid_input("mcp.read_resource requires a non-empty `uri` string")
        })?;
    let result = manager
        .read_resource(server, uri)
        .map_err(|err| AgentError::new(err.code(), err.to_string()))?;
    let contents = result
        .get("contents")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    Ok(json!({
        "server": server,
        "uri": uri,
        "contents": contents,
        "result": result,
    }))
}

fn execute_get_prompt(manager: &McpManager, input: &Value) -> AgentResult<Value> {
    let obj = input
        .as_object()
        .ok_or_else(|| AgentError::invalid_input("mcp.get_prompt input must be a JSON object"))?;
    let server = obj
        .get("server")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::invalid_input("mcp.get_prompt requires a non-empty `server` string")
        })?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::invalid_input("mcp.get_prompt requires a non-empty `name` string")
        })?;
    let arguments = match obj.get("arguments") {
        None | Some(Value::Null) => None,
        Some(val) if val.is_object() => Some(val.clone()),
        Some(_) => {
            return Err(AgentError::invalid_input(
                "mcp.get_prompt `arguments` must be a JSON object",
            ));
        }
    };
    let result = manager
        .get_prompt(server, name, arguments)
        .map_err(|err| AgentError::new(err.code(), err.to_string()))?;
    let description = result.get("description").cloned().unwrap_or(Value::Null);
    let messages = result
        .get("messages")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    Ok(json!({
        "server": server,
        "name": name,
        "description": description,
        "messages": messages,
        "result": result,
    }))
}

fn execute_list_resources(manager: &McpManager, input: &Value) -> AgentResult<Value> {
    let obj = input.as_object().ok_or_else(|| {
        AgentError::invalid_input("mcp.list_resources input must be a JSON object")
    })?;
    let server = obj
        .get("server")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::invalid_input("mcp.list_resources requires a non-empty `server` string")
        })?;
    let resources = manager
        .list_resources(server)
        .map_err(|err| AgentError::new(err.code(), err.to_string()))?;
    Ok(json!({
        "server": server,
        "resources": resources,
    }))
}

fn execute_list_prompts(manager: &McpManager, input: &Value) -> AgentResult<Value> {
    let obj = input
        .as_object()
        .ok_or_else(|| AgentError::invalid_input("mcp.list_prompts input must be a JSON object"))?;
    let server = obj
        .get("server")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::invalid_input("mcp.list_prompts requires a non-empty `server` string")
        })?;
    let prompts = manager
        .list_prompts(server)
        .map_err(|err| AgentError::new(err.code(), err.to_string()))?;
    Ok(json!({
        "server": server,
        "prompts": prompts,
    }))
}

fn validate_mcp_approval(
    execution: &AgentToolExecuteRequest,
    expected_side_effect: ToolSideEffect,
) -> AgentResult<()> {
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
    if req.tool != execution.name || req.side_effect != expected_side_effect {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            format!(
                "approval request does not match MCP tool `{}` ({expected_side_effect:?})",
                execution.name
            ),
        ));
    }
    let Some(call_id) = execution.call_id.as_deref() else {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            "tool call_id is required to bind approval decision",
        ));
    };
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
