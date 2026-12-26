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
use serde_json::{Map, Value, json};

use std::sync::Arc;

use crate::WorkspacePluginConfig;
use crate::sandbox::{
    StaticWorkspaceResolver, WorkspaceCreateDirResult, WorkspaceError, WorkspaceRenameResult,
    WorkspaceResolver, WorkspaceSandbox, WorkspaceSearchOptions, hold_file_changes,
};

/// Mutsuki plugin ID for LiliaCode workspace tools.
pub const PLUGIN_ID: &str = "lilia.plugin.workspace";
/// Mutsuki runner ID for LiliaCode workspace tools.
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.workspace.tools.runner";
/// Mutsuki task protocol handled by the workspace tools runner.
pub const WORKSPACE_TOOL_PROTOCOL: &str = "lilia.workspace.tool/execute@1";

/// Protocol marker for executing workspace sandbox tools.
#[derive(Clone, Debug)]
pub struct WorkspaceToolProtocol;

impl SdkProtocol for WorkspaceToolProtocol {
    const PROTOCOL_ID: &'static str = WORKSPACE_TOOL_PROTOCOL;
}

impl ProtocolSpec for WorkspaceToolProtocol {}

/// Returns the Mutsuki tool descriptors exposed by `lilia-plugin-workspace`.
pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {
    vec![
        routed_tool(
            "workspace.read_file",
            "Read a UTF-8 text file inside the workspace sandbox with optional line-range pagination; always read target lines before editing",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "max_bytes": { "type": "integer", "minimum": 1 },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 },
                    "offset_lines": { "type": "integer", "minimum": 0 },
                    "limit_lines": { "type": "integer", "minimum": 1 },
                    "line_numbers": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "workspace.list_dir",
            "List directory entries inside the workspace sandbox",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "max_entries": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "workspace.glob",
            "Find files matching a glob pattern inside the workspace sandbox",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "workspace.search_text",
            "Search for matching text or regex lines across files inside the workspace sandbox",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string" },
                    "path": { "type": "string" },
                    "case_sensitive": { "type": "boolean" },
                    "regex": { "type": "boolean" },
                    "max_matches": { "type": "integer", "minimum": 1 },
                    "context_lines": { "type": "integer", "minimum": 0, "maximum": 20 },
                    "file_glob": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "workspace.write_file",
            "Atomically create or overwrite a file inside the workspace sandbox (requires approval). Prefer workspace.edit_file or coding.apply_patch for existing files",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "workspace.edit_file",
            "Atomically apply a targeted search/replace edit inside the workspace sandbox after inspecting exact lines, with optional line range validation (requires approval)",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["path", "old_text", "new_text"],
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 },
                    "replace_all": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "workspace.delete_file",
            "Delete a regular file inside the workspace sandbox (requires approval)",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "workspace.rename_path",
            "Rename or move a file or directory inside the workspace sandbox (requires approval)",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["from", "to"],
                "properties": {
                    "from": { "type": "string" },
                    "to": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "workspace.create_dir",
            "Create a directory inside the workspace sandbox (requires approval)",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
    ]
}

fn routed_tool(
    name: &str,
    description: &str,
    side_effect: ToolSideEffect,
    requires_approval: bool,
    input_schema: Value,
) -> AgentToolDescriptor {
    let mut descriptor = ToolBuilder::for_protocol::<WorkspaceToolProtocol>(name, description)
        .input_schema(input_schema)
        .side_effect(side_effect)
        .requires_approval(requires_approval)
        .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

/// Builds the Mutsuki `PluginBuilder` hosting the workspace tools runner.
pub fn tools_plugin(config: WorkspacePluginConfig) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<WorkspaceToolProtocol>()
        .runner(Box::new(WorkspaceToolRunner::new(config)))
}

/// Mutsuki [`Runner`] executing `workspace.*` tool requests inside a [`WorkspaceSandbox`].
#[derive(Clone)]
pub struct WorkspaceToolRunner {
    descriptor: RunnerDescriptor,
    config: WorkspacePluginConfig,
    resolver: Arc<dyn WorkspaceResolver>,
}

impl WorkspaceToolRunner {
    /// Creates a workspace tool runner bound to `config.workspace_root` or `config.resolver()`.
    pub fn new(config: WorkspacePluginConfig) -> Self {
        let resolver = config.resolver();
        Self::from_parts(config, resolver)
    }

    /// Creates a workspace tool runner using an already initialized [`WorkspaceSandbox`].
    pub fn with_sandbox(sandbox: WorkspaceSandbox, config: WorkspacePluginConfig) -> Self {
        let resolver = Arc::new(StaticWorkspaceResolver::new(
            sandbox.root(),
            sandbox.max_read_bytes(),
        ));
        Self::from_parts(config, resolver)
    }

    fn from_parts(config: WorkspacePluginConfig, resolver: Arc<dyn WorkspaceResolver>) -> Self {
        let descriptor = orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID)
            .accepts::<WorkspaceToolProtocol>()
            .build();
        Self {
            descriptor,
            config,
            resolver,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != WORKSPACE_TOOL_PROTOCOL {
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
        result_event(
            task.task_id.clone(),
            "lilia.workspace.tool.executed",
            output,
        )
    }
}

impl Runner for WorkspaceToolRunner {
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
    config: &WorkspacePluginConfig,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    let input = request
        .input
        .as_object()
        .ok_or_else(|| AgentError::invalid_input("tool input must be a JSON object"))?;

    match request.name.as_str() {
        "workspace.read_file" => {
            let path = required_non_empty_string(input, "path")?;
            let max_bytes = optional_positive_usize(input, "max_bytes")?;
            let start_line = optional_positive_usize(input, "start_line")?;
            let end_line = optional_positive_usize(input, "end_line")?;
            let offset_lines = optional_non_negative_usize(input, "offset_lines")?;
            let limit_lines = optional_positive_usize(input, "limit_lines")?;
            let line_numbers = optional_bool(input, "line_numbers")?.unwrap_or(true);
            let (req_start, req_end) = if start_line.is_some()
                || end_line.is_some()
                || offset_lines.is_some()
                || limit_lines.is_some()
            {
                let effective_start =
                    start_line.unwrap_or_else(|| offset_lines.unwrap_or(0).saturating_add(1));
                let effective_end = match (end_line, limit_lines) {
                    (Some(end), Some(limit)) => {
                        Some(end.min(effective_start.saturating_add(limit.saturating_sub(1))))
                    }
                    (Some(end), None) => Some(end),
                    (None, Some(limit)) => {
                        Some(effective_start.saturating_add(limit.saturating_sub(1)))
                    }
                    (None, None) => None,
                };
                (Some(effective_start), effective_end)
            } else {
                (None, None)
            };
            let read = sandbox
                .read_file_structured(&path, req_start, req_end, max_bytes, line_numbers)
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(read)
        }
        "workspace.list_dir" => {
            let path = optional_string(input, "path")?.unwrap_or_else(|| ".".to_owned());
            let max_entries = optional_positive_usize(input, "max_entries")?
                .unwrap_or(config.max_list_entries)
                .min(config.max_list_entries);
            let listed = sandbox
                .list_dir(&path, max_entries)
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(listed)
        }
        "workspace.glob" => {
            let pattern = required_non_empty_string(input, "pattern")?;
            let path = optional_string(input, "path")?;
            let max_results = optional_positive_usize(input, "max_results")?
                .unwrap_or(config.max_list_entries)
                .min(config.max_list_entries);
            let result = sandbox
                .glob(path.as_deref(), &pattern, max_results)
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(result)
        }
        "workspace.search_text" => {
            let query = required_non_empty_string(input, "query")?;
            let path = optional_string(input, "path")?;
            let case_sensitive = optional_bool(input, "case_sensitive")?.unwrap_or(true);
            let use_regex = optional_bool(input, "regex")?.unwrap_or(false);
            let max_matches = optional_positive_usize(input, "max_matches")?
                .unwrap_or(config.max_search_matches)
                .min(config.max_search_matches);
            let context_lines = optional_non_negative_usize(input, "context_lines")?
                .unwrap_or(0)
                .min(20);
            let file_glob = optional_string(input, "file_glob")?;
            let result = sandbox
                .search_text_detailed(WorkspaceSearchOptions {
                    path: path.as_deref(),
                    query: &query,
                    case_sensitive,
                    use_regex,
                    max_matches,
                    max_file_bytes: config.max_search_file_bytes,
                    context_lines,
                    file_glob: file_glob.as_deref(),
                })
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(result)
        }
        "workspace.write_file" => {
            validate_write_approval(request)?;
            let path = required_non_empty_string(input, "path")?;
            let content = required_string_allow_empty(input, "content")?;
            let _changes = hold_file_changes();
            let written = sandbox
                .write_atomic(&path, content.as_bytes())
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(written)
        }
        "workspace.edit_file" => {
            validate_write_approval(request)?;
            let path = required_non_empty_string(input, "path")?;
            let old_text = required_string_allow_empty(input, "old_text")?;
            let new_text = required_string_allow_empty(input, "new_text")?;
            let start_line = optional_positive_usize(input, "start_line")?;
            let end_line = optional_positive_usize(input, "end_line")?;
            let replace_all = optional_bool(input, "replace_all")?.unwrap_or(false);
            let edited = sandbox
                .edit_file(
                    &path,
                    &old_text,
                    &new_text,
                    start_line,
                    end_line,
                    replace_all,
                )
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(edited)
        }
        "workspace.delete_file" => {
            validate_write_approval(request)?;
            let path = required_non_empty_string(input, "path")?;
            let _changes = hold_file_changes();
            let deleted = sandbox
                .delete_file(&path)
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(deleted)
        }
        "workspace.rename_path" => {
            validate_write_approval(request)?;
            let from = required_non_empty_string(input, "from")?;
            let to = required_non_empty_string(input, "to")?;
            let _changes = hold_file_changes();
            let renamed = sandbox
                .rename_path(&from, &to)
                .map_err(workspace_to_agent_error)?;
            let to_rel = sandbox
                .relative_path(&renamed)
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(WorkspaceRenameResult { from, to: to_rel })
        }
        "workspace.create_dir" => {
            validate_write_approval(request)?;
            let path = required_non_empty_string(input, "path")?;
            let _changes = hold_file_changes();
            let existed = sandbox.resolve_existing(&path).is_ok();
            let created = sandbox
                .create_dir(&path)
                .map_err(workspace_to_agent_error)?;
            let rel_path = sandbox
                .relative_path(&created)
                .map_err(workspace_to_agent_error)?;
            serialize_tool_output(WorkspaceCreateDirResult {
                path: rel_path,
                created: !existed,
            })
        }
        other => Err(AgentError::not_found(format!(
            "unknown workspace tool `{other}`"
        ))),
    }
}

fn validate_write_approval(execution: &AgentToolExecuteRequest) -> AgentResult<()> {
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
    if req.tool != execution.name || req.side_effect != ToolSideEffect::WorkspaceWrite {
        return Err(AgentError::new(
            "agent.approval.invalid_binding",
            format!("approval request does not match {}", execution.name),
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

fn workspace_to_agent_error(error: WorkspaceError) -> AgentError {
    AgentError::new(error.code(), error.to_string())
}

fn serialize_tool_output(value: impl serde::Serialize) -> AgentResult<Value> {
    serde_json::to_value(value).map_err(|err| AgentError::invalid_input(err.to_string()))
}

fn required_non_empty_string(input: &Map<String, Value>, field: &str) -> AgentResult<String> {
    let value = required_string_allow_empty(input, field)?;
    if value.trim().is_empty() {
        return Err(AgentError::invalid_input(format!(
            "tool input `{field}` must not be empty"
        )));
    }
    Ok(value)
}

fn required_string_allow_empty(input: &Map<String, Value>, field: &str) -> AgentResult<String> {
    match input.get(field) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be a string"
        ))),
        None => Err(AgentError::invalid_input(format!(
            "tool input requires `{field}`"
        ))),
    }
}

fn optional_string(input: &Map<String, Value>, field: &str) -> AgentResult<Option<String>> {
    match input.get(field) {
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be a string"
        ))),
    }
}

fn optional_bool(input: &Map<String, Value>, field: &str) -> AgentResult<Option<bool>> {
    match input.get(field) {
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be a boolean"
        ))),
    }
}

fn optional_non_negative_usize(
    input: &Map<String, Value>,
    field: &str,
) -> AgentResult<Option<usize>> {
    match input.get(field) {
        Some(Value::Number(value)) => {
            let parsed = value.as_u64().ok_or_else(|| {
                AgentError::invalid_input(format!(
                    "tool input `{field}` must be a non-negative integer"
                ))
            })?;
            let clamped = usize::try_from(parsed).map_err(|_| {
                AgentError::invalid_input(format!("tool input `{field}` exceeds platform usize"))
            })?;
            Ok(Some(clamped))
        }
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be an integer"
        ))),
    }
}

fn optional_positive_usize(input: &Map<String, Value>, field: &str) -> AgentResult<Option<usize>> {
    match input.get(field) {
        Some(Value::Number(value)) => {
            let parsed = value.as_u64().ok_or_else(|| {
                AgentError::invalid_input(format!(
                    "tool input `{field}` must be a positive integer"
                ))
            })?;
            let clamped = usize::try_from(parsed).map_err(|_| {
                AgentError::invalid_input(format!("tool input `{field}` exceeds platform usize"))
            })?;
            if clamped == 0 {
                return Err(AgentError::invalid_input(format!(
                    "tool input `{field}` must be greater than zero"
                )));
            }
            Ok(Some(clamped))
        }
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(AgentError::invalid_input(format!(
            "tool input `{field}` must be an integer"
        ))),
    }
}
