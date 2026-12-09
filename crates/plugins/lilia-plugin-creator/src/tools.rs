use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AgentError, AgentPermissionMode, AgentResult,
    AgentToolDescriptor, AgentToolExecuteRequest, CONTEXT_SOURCE_PROVIDER,
    ContextInjectionPlacement, ContextItemRef, ContextPriority, ContextProvenance,
    ContextProviderRequest, ContextProviderResult, PermissionDecisionKind, ToolSideEffect,
    ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    AgentContextProviderCollectProtocol, ToolBuilder, orchestration_runner, result_event,
    runtime_failure, task_payload, unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, DomainEvent, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
};
use serde_json::{Map, Value, json};

use crate::introspect::{RuntimeIntrospection, inspect_runtime};
use crate::manifest::UserPluginKind;
use crate::reload::{
    ReloadOptions, delete_user_plugin, reload_user_plugin_live, unload_user_plugin,
};
use crate::scaffold::{ScaffoldPluginRequest, scaffold_user_plugin};
use crate::validate::{ValidationOptions, validate_user_plugin_with_options};
use crate::{CreatorError, CreatorPluginConfig};

/// Mutsuki plugin ID for LiliaCode creator tools.
pub const PLUGIN_ID: &str = "lilia.plugin.creator";
/// Mutsuki runner ID for LiliaCode creator tools.
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.creator.tools.runner";
/// Mutsuki task protocol handled by the creator tools runner.
pub const CREATOR_TOOL_PROTOCOL: &str = "lilia.creator.tool/execute@1";
/// Mutsuki plugin ID hosting the creator plugins context provider runner.
pub const CONTEXT_PLUGIN_ID: &str = "lilia.plugin.creator.context";
/// Mutsuki context provider ID for active plugin scopes and user plugins.
pub const CONTEXT_PROVIDER_ID: &str = "lilia.context.plugins";

/// Protocol marker for executing creator plugin management tools.
#[derive(Clone, Debug)]
pub struct CreatorToolProtocol;

impl SdkProtocol for CreatorToolProtocol {
    const PROTOCOL_ID: &'static str = CREATOR_TOOL_PROTOCOL;
}

impl ProtocolSpec for CreatorToolProtocol {}

/// Returns the Mutsuki tool descriptors exposed by `lilia-plugin-creator`.
pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {
    vec![
        routed_tool(
            "creator.inspect_runtime",
            "Inspect active mode, Mutsuki scopes, registered tools, context providers, and loaded user plugins before modifying or reloading extensions.",
            ToolSideEffect::None,
            false,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "creator.validate_plugin",
            "Validate a user plugin under $LILIA_HOME/plugins/<plugin_id> (with optional build and conformance checks) before attempting a live reload.",
            ToolSideEffect::WorkspaceRead,
            false,
            json!({
                "type": "object",
                "required": ["plugin_id"],
                "properties": {
                    "plugin_id": { "type": "string" },
                    "run_build_check": { "type": "boolean" },
                    "run_conformance_check": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "creator.scaffold_plugin",
            "Scaffold a Mutsuki Rust or runnable Process user plugin under $LILIA_HOME/plugins/<plugin_id> (requires approval)",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["plugin_id", "name", "description"],
                "properties": {
                    "plugin_id": { "type": "string" },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "tool_name": { "type": "string" },
                    "kind": { "type": "string", "enum": ["rust_crate", "process"] }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "creator.reload_plan",
            "Validate, run conformance checks, and atomically hot-reload a user plugin with rollback on failure (requires approval; validate first).",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["plugin_id"],
                "properties": {
                    "plugin_id": { "type": "string" },
                    "run_build_check": { "type": "boolean" },
                    "run_conformance_check": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "creator.unload_plugin",
            "Unload a live user plugin process, unregister its active tools, and dispose its runtime scopes (requires approval)",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["plugin_id"],
                "properties": {
                    "plugin_id": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        routed_tool(
            "creator.delete_plugin",
            "Unload a user plugin and permanently delete its directory under $LILIA_HOME/plugins/<plugin_id> (requires approval)",
            ToolSideEffect::WorkspaceWrite,
            true,
            json!({
                "type": "object",
                "required": ["plugin_id"],
                "properties": {
                    "plugin_id": { "type": "string" }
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
    let mut descriptor = ToolBuilder::for_protocol::<CreatorToolProtocol>(name, description)
        .input_schema(input_schema)
        .side_effect(side_effect)
        .requires_approval(requires_approval)
        .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

/// Builds the Mutsuki `PluginBuilder` hosting the creator tools runner.
pub fn tools_plugin(config: CreatorPluginConfig) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<CreatorToolProtocol>()
        .runner(Box::new(CreatorToolRunner::new(config)))
}

/// Builds the Mutsuki `PluginBuilder` hosting the creator context provider runner.
pub fn context_plugin(config: CreatorPluginConfig) -> PluginBuilder {
    PluginBuilder::new(CONTEXT_PLUGIN_ID)
        .protocol::<AgentContextProviderCollectProtocol>()
        .runner(Box::new(CreatorContextRunner::new(config)))
}

/// Mutsuki [`Runner`] executing `creator.*` tool requests.
pub struct CreatorToolRunner {
    descriptor: RunnerDescriptor,
    config: CreatorPluginConfig,
}

impl CreatorToolRunner {
    /// Creates a creator tools runner configured with `config`.
    pub fn new(config: CreatorPluginConfig) -> Self {
        let descriptor = orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID)
            .accepts::<CreatorToolProtocol>()
            .build();
        Self { descriptor, config }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != CREATOR_TOOL_PROTOCOL {
            return Err(unsupported_protocol(PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(PLUGIN_ID, task)?;
        let output = execute_tool_request(&self.config, &request)
            .map_err(|err| runtime_failure(PLUGIN_ID, &task.task_id, err))?;
        result_event(task.task_id.clone(), "lilia.creator.tool.executed", output)
    }
}

impl Runner for CreatorToolRunner {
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

/// Executes a single [`AgentToolExecuteRequest`] for `creator.*` tools.
pub fn execute_tool_request(
    config: &CreatorPluginConfig,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    let input = request
        .input
        .as_object()
        .ok_or_else(|| AgentError::invalid_input("tool input must be a JSON object"))?;

    match request.name.as_str() {
        "creator.inspect_runtime" => {
            let active_mode = config.current_active_mode();
            let introspection = inspect_runtime(
                &active_mode,
                &config.scope_manager,
                &config.tools,
                &config.mounted_context_providers,
                &config.plugins_root,
            )
            .map_err(creator_to_agent_error)?;
            serialize_tool_output(introspection)
        }
        "creator.validate_plugin" => {
            let plugin_id = required_non_empty_string(input, "plugin_id")?;
            let options = ValidationOptions {
                run_build_check: optional_bool(input, "run_build_check")?.unwrap_or(false),
                run_conformance_check: optional_bool(input, "run_conformance_check")?
                    .unwrap_or(false),
                ..ValidationOptions::default()
            };
            let report =
                validate_user_plugin_with_options(&config.plugins_root, &plugin_id, &options)
                    .map_err(creator_to_agent_error)?;
            serialize_tool_output(report)
        }
        "creator.scaffold_plugin" => {
            validate_write_approval(request)?;
            let plugin_id = required_non_empty_string(input, "plugin_id")?;
            let name = required_non_empty_string(input, "name")?;
            let description = required_non_empty_string(input, "description")?;
            let tool_name = optional_string(input, "tool_name")?;
            let kind = match optional_string(input, "kind")?.as_deref() {
                None | Some("rust_crate") => UserPluginKind::RustCrate,
                Some("process") => UserPluginKind::Process,
                Some(other) => {
                    return Err(AgentError::invalid_input(format!(
                        "unsupported plugin kind `{other}`; expected `rust_crate` or `process`"
                    )));
                }
            };
            let scaffold_req = ScaffoldPluginRequest {
                plugin_id,
                name,
                description,
                tool_name,
                kind,
            };
            let result = scaffold_user_plugin(&config.plugins_root, &scaffold_req)
                .map_err(creator_to_agent_error)?;
            serialize_tool_output(result)
        }
        "creator.reload_plan" => {
            validate_write_approval(request)?;
            let plugin_id = required_non_empty_string(input, "plugin_id")?;
            let options = ReloadOptions {
                run_build_check: optional_bool(input, "run_build_check")?.unwrap_or(true),
                run_conformance_check: optional_bool(input, "run_conformance_check")?
                    .unwrap_or(true),
            };
            let receipt = reload_user_plugin_live(config, &plugin_id, &options)
                .map_err(creator_to_agent_error)?;
            if let Some(hook) = &config.on_live_reload {
                hook();
            }
            serialize_tool_output(receipt)
        }
        "creator.unload_plugin" => {
            validate_write_approval(request)?;
            let plugin_id = required_non_empty_string(input, "plugin_id")?;
            let receipt = unload_user_plugin(config, &plugin_id).map_err(creator_to_agent_error)?;
            if let Some(hook) = &config.on_live_reload {
                hook();
            }
            serialize_tool_output(receipt)
        }
        "creator.delete_plugin" => {
            validate_write_approval(request)?;
            let plugin_id = required_non_empty_string(input, "plugin_id")?;
            let receipt = delete_user_plugin(config, &plugin_id).map_err(creator_to_agent_error)?;
            if let Some(hook) = &config.on_live_reload {
                hook();
            }
            serialize_tool_output(receipt)
        }
        other => Err(AgentError::not_found(format!(
            "unknown creator tool `{other}`"
        ))),
    }
}

/// Collects deterministic [`ContextItemRef`] summaries of active Mutsuki scopes and user plugins.
pub fn collect_context_items(
    config: &CreatorPluginConfig,
    source_version: &str,
) -> Result<Vec<ContextItemRef>, CreatorError> {
    let active_mode = config.current_active_mode();
    let introspection = inspect_runtime(
        &active_mode,
        &config.scope_manager,
        &config.tools,
        &config.mounted_context_providers,
        &config.plugins_root,
    )?;

    let summary = format_introspection_summary(&introspection);
    let estimated_bytes = summary.len() as u64;
    let estimated_tokens = estimated_bytes.div_ceil(4).max(1);

    let mut items = vec![ContextItemRef {
        item_id: "creator:plugins_runtime".to_owned(),
        category: "plugins_runtime".to_owned(),
        summary,
        details: None,
        priority: ContextPriority::Normal,
        estimated_tokens,
        estimated_bytes,
        provenance: ContextProvenance::new(
            CONTEXT_PROVIDER_ID,
            CONTEXT_SOURCE_PROVIDER,
            "creator:plugins_runtime",
            source_version,
        ),
        required: false,
        placement: ContextInjectionPlacement::Trailing,
    }];
    let mounted_set: std::collections::BTreeSet<String> = config
        .mounted_context_providers
        .iter()
        .cloned()
        .collect();
    items.extend(config.runtime.try_collect_all_user_context_items(
        source_version,
        &json!({}),
        None,
        &mounted_set,
    )?);
    Ok(items)
}

fn format_introspection_summary(introspection: &RuntimeIntrospection) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Creator runtime introspection (mode: {}):",
        introspection.active_mode
    ));

    if introspection.scopes.is_empty() {
        lines.push("Active scopes: none".to_owned());
    } else {
        lines.push(format!("Scopes ({}):", introspection.scopes.len()));
        for scope in &introspection.scopes {
            lines.push(format!(
                "- {} [gen={}, state={}, id={}]",
                scope.plugin_id, scope.generation, scope.state, scope.scope_id
            ));
        }
    }

    if introspection.user_plugins.is_empty() {
        lines.push("User plugins: none installed.".to_owned());
    } else {
        lines.push(format!(
            "User plugins ({}):",
            introspection.user_plugins.len()
        ));
        for plugin in &introspection.user_plugins {
            let status = if plugin.valid { "valid" } else { "invalid" };
            lines.push(format!(
                "- {} ({}) [{}]",
                plugin.plugin_id,
                if plugin.version.is_empty() {
                    "unversioned"
                } else {
                    plugin.version.as_str()
                },
                status
            ));
        }
    }

    lines.join("\n")
}

/// Mutsuki [`Runner`] handling `AgentContextProviderCollectProtocol` for [`CONTEXT_PROVIDER_ID`].
pub struct CreatorContextRunner {
    descriptor: RunnerDescriptor,
    config: CreatorPluginConfig,
}

impl CreatorContextRunner {
    /// Creates a creator context runner configured with `config`.
    pub fn new(config: CreatorPluginConfig) -> Self {
        // Runner ID matches CONTEXT_PROVIDER_ID so ContextBuilder targets it via runner_hint.
        let descriptor = orchestration_runner(CONTEXT_PROVIDER_ID, CONTEXT_PLUGIN_ID)
            .accepts::<AgentContextProviderCollectProtocol>()
            .build();
        Self { descriptor, config }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL {
            return Err(unsupported_protocol(CONTEXT_PLUGIN_ID, task));
        }
        let request: ContextProviderRequest = task_payload(CONTEXT_PLUGIN_ID, task)?;
        if request.provider_id != CONTEXT_PROVIDER_ID {
            return Err(runtime_failure(
                CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(format!(
                    "context provider `{CONTEXT_PROVIDER_ID}` cannot serve `{}`",
                    request.provider_id
                )),
            ));
        }

        let source_version = request
            .input
            .get("source_version")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("1");
        let mut items = collect_context_items(&self.config, source_version).map_err(|err| {
            runtime_failure(
                CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::new(err.code(), err.to_string()),
            )
        })?;

        let query_text = request
            .query
            .as_deref()
            .or_else(|| request.input.get("query").and_then(Value::as_str))
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_ascii_lowercase);
        if let Some(q) = query_text {
            let filtered: Vec<_> = items
                .iter()
                .filter(|item| {
                    item.item_id == "creator:plugins_runtime"
                        || item.item_id.to_ascii_lowercase().contains(&q)
                        || item.category.to_ascii_lowercase().contains(&q)
                        || item.summary.to_ascii_lowercase().contains(&q)
                })
                .cloned()
                .collect();
            if !filtered.is_empty() {
                items = filtered;
            }
        }

        let summary = items
            .iter()
            .map(|item| item.summary.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let estimated_tokens = items.iter().map(|item| item.estimated_tokens).sum();
        let estimated_bytes = summary.len() as u64;
        let required = request
            .input
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let output = ContextProviderResult {
            provider_id: request.provider_id,
            summary,
            details: None,
            estimated_tokens,
            estimated_bytes,
            priority: 0,
            required,
            placement: ContextInjectionPlacement::Trailing,
        };
        let output_value = serde_json::to_value(&output).map_err(|err| {
            runtime_failure(
                CONTEXT_PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(err.to_string()),
            )
        })?;
        let items_value = json!({
            "provider_id": CONTEXT_PROVIDER_ID,
            "items": items,
        });

        let mut result = RunnerResult::completed(task.task_id.clone());
        result.output = Some(output_value.clone());
        result.events.push(DomainEvent {
            event_id: format!("{}:items", task.task_id),
            kind: "lilia.context.plugins.items".into(),
            payload: items_value,
        });
        result.events.push(DomainEvent {
            event_id: format!("{}:result", task.task_id),
            kind: "lilia.context.plugins.collected".into(),
            payload: output_value,
        });
        Ok(result)
    }
}

impl Runner for CreatorContextRunner {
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
            format!("approval request does not match `{}`", execution.name),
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

fn creator_to_agent_error(error: CreatorError) -> AgentError {
    AgentError::new(error.code(), error.to_string())
}

fn serialize_tool_output(value: impl serde::Serialize) -> AgentResult<Value> {
    serde_json::to_value(value).map_err(|err| AgentError::invalid_input(err.to_string()))
}

fn required_non_empty_string(input: &Map<String, Value>, field: &str) -> AgentResult<String> {
    match input.get(field) {
        Some(Value::String(value)) => {
            if value.trim().is_empty() {
                return Err(AgentError::invalid_input(format!(
                    "tool input `{field}` must not be empty"
                )));
            }
            Ok(value.clone())
        }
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
