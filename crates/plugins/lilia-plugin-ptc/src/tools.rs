use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mutsuki_agent_contracts::{
    AgentError, AgentResult, AgentToolDescriptor, AgentToolExecuteRequest, AgentToolExecution,
    ToolSideEffect, ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    ToolBuilder, orchestration_runner, result_event, runtime_failure, task_payload,
    unsupported_protocol,
};
use mutsuki_agent_services::ToolRegistry;
use mutsuki_runtime_contracts::{RunnerResult, ScalarValue, Task, TaskOutcome};
use mutsuki_runtime_sdk::{
    AsyncRunnerContext, PluginBuilder, ProtocolSpec, RuntimeClientRef, RuntimeFailure,
    RuntimeResult, SdkProtocol, TaskAwaitRunnerAdapter, TaskBatchBuilder,
};
use serde_json::{Value, json};

use crate::evaluator::{
    CANCELLED, PtcDispatchFuture, PtcEvalOptions, PtcPluginConfig, PtcStopCheck, PtcToolDispatcher,
    TIMED_OUT, evaluate_program, extract_context_string_set, is_forbidden_ptc_tool,
    read_ptc_artifact,
};
use crate::program::PtcProgram;
use crate::sandbox::{PtcScriptProgram, evaluate_script};

/// Input accepted by `run_tool_program`: either a QuickJS ES2020 `script` or structured `steps`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum PtcExecutionInput {
    Script(PtcScriptProgram),
    Program(PtcProgram),
}

/// Mutsuki plugin ID for LiliaCode Programmatic Tool Calling (PTC).
pub const PLUGIN_ID: &str = "lilia.plugin.ptc";
/// Mutsuki runner ID for LiliaCode PTC execution.
pub const TOOLS_RUNNER_ID: &str = "lilia.plugin.ptc.tools.runner";
/// Mutsuki task protocol handled by the PTC tools runner.
pub const PTC_TOOL_PROTOCOL: &str = "lilia.ptc.tool/execute@1";
/// Tool name exposed by `lilia-plugin-ptc`.
pub const PTC_TOOL_NAME: &str = "run_tool_program";
/// Tool name exposed by `lilia-plugin-ptc` for reading spilled PTC artifacts safely.
pub const PTC_READ_ARTIFACT_TOOL_NAME: &str = "ptc.read_artifact";
const DYNAMIC_USER_PLUGIN_TOOL_PROTOCOL: &str = "lilia.creator.user_plugin/execute@1";
const DYNAMIC_MCP_TOOL_PROTOCOL: &str = "lilia.mcp.tool/execute@1";

const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, serde::Deserialize)]
struct ReadArtifactInput {
    path: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_read_artifact_max_bytes")]
    max_bytes: usize,
}

const fn default_read_artifact_max_bytes() -> usize {
    32 * 1024
}

/// Protocol marker for executing typed PTC tool programs.
#[derive(Clone, Debug)]
pub struct PtcToolProtocol;

impl SdkProtocol for PtcToolProtocol {
    const PROTOCOL_ID: &'static str = PTC_TOOL_PROTOCOL;
}

impl ProtocolSpec for PtcToolProtocol {}

/// Returns the Mutsuki tool descriptors exposed by `lilia-plugin-ptc`.
pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {
    let mut descriptor = ToolBuilder::for_protocol::<PtcToolProtocol>(
        PTC_TOOL_NAME,
        "Execute a sandboxed QuickJS ES2020 script (`script`) with `tools.<name>(args)`, `tools.parallel([...])`, and `Promise.all` (or structured `steps`) over registered tools. Prefer batching 3+ independent read/search/filter operations here to save turns and keep context clean",
    )
    .input_schema(json!({
        "type": "object",
        "properties": {
            "script": {
                "type": "string",
                "description": "ES2020 JavaScript body executed inside QuickJS sandbox with `tools.<name>(args)`, `tools.call(name, args)`, `tools.parallel([...])`, and `await Promise.all([tools.async.<name>(args), ...])`. Return a JSON-serializable value."
            },
            "steps": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["kind", "id"],
                    "properties": {
                        "kind": {
                            "type": "string",
                            "enum": ["call", "parallel", "map", "filter", "project"]
                        },
                        "id": { "type": "string" }
                    }
                }
            },
            "max_steps": { "type": "integer", "minimum": 1 },
            "max_parallel_calls": { "type": "integer", "minimum": 1 },
            "max_output_bytes": { "type": "integer", "minimum": 1 },
            "timeout_ms": { "type": "integer", "minimum": 1 }
        },
        "additionalProperties": false
    }))
    .side_effect(ToolSideEffect::WorkspaceRead)
    .requires_approval(false)
    .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    let mut read_artifact_descriptor = ToolBuilder::for_protocol::<PtcToolProtocol>(
        PTC_READ_ARTIFACT_TOOL_NAME,
        "Read a bounded slice of a spilled PTC artifact file produced by `run_tool_program`",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["path"],
        "properties": {
            "path": { "type": "string", "description": "Spilled artifact filename or path under artifacts_dir" },
            "offset": { "type": "integer", "minimum": 0 },
            "max_bytes": { "type": "integer", "minimum": 1, "maximum": 262144 }
        },
        "additionalProperties": false
    }))
    .side_effect(ToolSideEffect::WorkspaceRead)
    .requires_approval(false)
    .build();
    read_artifact_descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    vec![descriptor, read_artifact_descriptor]
}

/// Builds the Mutsuki `PluginBuilder` hosting the PTC runner.
pub fn tools_plugin(
    client: RuntimeClientRef,
    config: PtcPluginConfig,
    tools: ToolRegistry,
) -> PluginBuilder {
    PluginBuilder::new(PLUGIN_ID)
        .protocol::<PtcToolProtocol>()
        .runner(Box::new(tools_runner(client, config, tools)))
}

/// Builds the [`TaskAwaitRunnerAdapter`] executing `run_tool_program` directly against
/// child tool `target_protocol_id`s via [`AsyncRunnerContext`].
pub fn tools_runner(
    client: RuntimeClientRef,
    config: PtcPluginConfig,
    tools: ToolRegistry,
) -> TaskAwaitRunnerAdapter {
    let mut descriptor =
        orchestration_runner(TOOLS_RUNNER_ID, PLUGIN_ID).accepts::<PtcToolProtocol>();
    let mut required_protocols = BTreeSet::new();
    for tool in tools
        .list(mutsuki_agent_contracts::AgentToolListRequest::default())
        .tools
    {
        if matches!(tool.execution, AgentToolExecution::Routed)
            && !is_forbidden_ptc_tool(&tool.name, &tool.target_protocol_id)
            && required_protocols.insert(tool.target_protocol_id.clone())
        {
            descriptor = descriptor.requires_protocol(tool.target_protocol_id);
        }
    }
    for dynamic_proto in [DYNAMIC_USER_PLUGIN_TOOL_PROTOCOL, DYNAMIC_MCP_TOOL_PROTOCOL] {
        if required_protocols.insert(dynamic_proto.to_owned()) {
            descriptor = descriptor.requires_protocol(dynamic_proto);
        }
    }
    let descriptor = descriptor.build();
    let batch_client = client.clone();
    TaskAwaitRunnerAdapter::new(
        descriptor,
        client,
        Box::new(move |ctx, task| {
            let config = config.clone();
            let tools = tools.clone();
            let batch_client = batch_client.clone();
            Box::pin(async move { run_task(tools, config, batch_client, ctx, task).await })
        }),
    )
    .with_self_call_policy(false)
}

async fn run_task(
    tools: ToolRegistry,
    config: PtcPluginConfig,
    client: RuntimeClientRef,
    ctx: AsyncRunnerContext,
    task: Task,
) -> RuntimeResult<RunnerResult> {
    if task.protocol_id != PTC_TOOL_PROTOCOL {
        return Err(unsupported_protocol(PLUGIN_ID, &task));
    }
    let request: AgentToolExecuteRequest = task_payload(PLUGIN_ID, &task)?;
    if request.name == PTC_READ_ARTIFACT_TOOL_NAME {
        let input: ReadArtifactInput = serde_json::from_value(request.input).map_err(|err| {
            runtime_failure(
                PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(format!("invalid ptc.read_artifact payload: {err}")),
            )
        })?;
        let out = read_ptc_artifact(
            config.artifacts_dir.as_deref(),
            &input.path,
            input.offset,
            input.max_bytes,
        )
        .map_err(|err| runtime_failure(PLUGIN_ID, &task.task_id, err.into_agent_error()))?;
        return result_event(task.task_id, "lilia.ptc.artifact.read", out);
    }
    if request.name != PTC_TOOL_NAME {
        return Err(runtime_failure(
            PLUGIN_ID,
            &task.task_id,
            AgentError::not_found(format!("unknown PTC tool `{}`", request.name)),
        ));
    }

    let input_payload: PtcExecutionInput =
        serde_json::from_value(request.input).map_err(|err| {
            runtime_failure(
                PLUGIN_ID,
                &task.task_id,
                AgentError::invalid_input(format!(
                    "invalid PTC payload (expected `script` or `steps`): {err}"
                )),
            )
        })?;

    let allowed_tools = config
        .allowed_tools_resolver
        .as_ref()
        .and_then(|resolver| resolver(request.session_id.as_deref()));
    let mut session_allowed_tools = config
        .session_allowed_tools_resolver
        .as_ref()
        .and_then(|resolver| resolver(request.session_id.as_deref()))
        .unwrap_or_default();
    let mut preapproved_scopes = BTreeSet::new();
    if let Some(ctx_val) = request.context.as_ref() {
        session_allowed_tools.extend(extract_context_string_set(ctx_val, "session_allowed_tools"));
        preapproved_scopes.extend(extract_context_string_set(ctx_val, "preapproved_scopes"));
    }
    let stopped = config
        .stop_resolver
        .as_ref()
        .zip(request.session_id.as_deref())
        .map(|(resolver, session_id)| resolver(session_id));
    let options = PtcEvalOptions {
        session_id: request.session_id,
        permission_mode: request.permission_mode,
        approvals: request.approval.into_iter().collect(),
        context: request.context,
        hook: config.hook.clone(),
        allowed_tools,
        session_allowed_tools,
        preapproved_scopes,
        stopped: stopped.clone(),
    };

    let dispatcher = MutsukiRunnerDispatcher {
        ctx,
        client,
        batch_seq: Arc::new(AtomicU64::new(1)),
        stopped,
    };
    let result = match input_payload {
        PtcExecutionInput::Script(script_prog) => {
            evaluate_script(&script_prog, &tools, &dispatcher, &config, &options).await
        }
        PtcExecutionInput::Program(program) => {
            evaluate_program(&program, &tools, &dispatcher, &config, &options).await
        }
    }
    .map_err(|err| runtime_failure(PLUGIN_ID, &task.task_id, err.into_agent_error()))?;

    result_event(task.task_id, "lilia.ptc.tool.executed", result)
}

/// Dispatches child tool calls directly to each tool descriptor's `target_protocol_id`.
///
/// Single calls use [`AsyncRunnerContext::call_raw`], while multi-call batches submit a single
/// [`TaskBatch`] through [`RuntimeClientRef::submit_batch`] and await all handles concurrently.
struct MutsukiRunnerDispatcher {
    ctx: AsyncRunnerContext,
    client: RuntimeClientRef,
    batch_seq: Arc<AtomicU64>,
    stopped: Option<PtcStopCheck>,
}

impl PtcToolDispatcher for MutsukiRunnerDispatcher {
    fn call_tool<'a>(
        &'a self,
        descriptor: &'a AgentToolDescriptor,
        request: AgentToolExecuteRequest,
    ) -> PtcDispatchFuture<'a> {
        Box::pin(async move {
            let payload = target_payload(descriptor, &request)?;
            let outcome = self
                .ctx
                .call_raw(descriptor.target_protocol_id.clone(), payload)
                .await
                .map_err(runtime_failure_to_agent_error)?;
            decode_child_outcome(outcome.into_outcome())
        })
    }

    fn call_batch_settled<'a>(
        &'a self,
        calls: Vec<(AgentToolDescriptor, AgentToolExecuteRequest)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<AgentResult<Value>>> + Send + 'a>>
    {
        Box::pin(async move {
            let len = calls.len();
            match self.dispatch_batch_outcomes(calls).await {
                Ok(settled) => settled,
                Err(err) => (0..len)
                    .map(|_| Err(AgentError::new(err.code.clone(), err.message.clone())))
                    .collect(),
            }
        })
    }
}

impl MutsukiRunnerDispatcher {
    async fn dispatch_batch_outcomes(
        &self,
        calls: Vec<(AgentToolDescriptor, AgentToolExecuteRequest)>,
    ) -> AgentResult<Vec<AgentResult<Value>>> {
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        if calls.len() == 1 {
            let (descriptor, request) = calls.into_iter().next().expect("single call");
            return Ok(vec![self.call_tool(&descriptor, request).await]);
        }

        let seq = self.batch_seq.fetch_add(1, Ordering::Relaxed);
        let batch_id = format!("{}:ptc-batch:{seq}", self.ctx.task_id());
        let mut prepared = Vec::with_capacity(calls.len());
        let mut builder = TaskBatchBuilder::new(batch_id.clone());
        for (idx, (descriptor, request)) in calls.into_iter().enumerate() {
            let payload = target_payload(&descriptor, &request)?;
            let proto = descriptor.target_protocol_id;
            let child_task = Task::new(format!("{batch_id}:{idx}"), proto.clone(), payload.clone());
            prepared.push((proto, payload));
            builder = builder.task(child_task);
        }
        let handles = match self.client.submit_batch(builder.build()) {
            Ok(handles) => handles,
            Err(failure) if failure.error().code == "runtime.unsupported" => {
                let mut fallback_results = Vec::with_capacity(prepared.len());
                for (proto, payload) in prepared {
                    match self.ctx.call_raw(proto, payload).await {
                        Ok(outcome) => {
                            fallback_results.push(decode_child_outcome(outcome.into_outcome()));
                        }
                        Err(fail) => {
                            fallback_results.push(Err(runtime_failure_to_agent_error(fail)));
                        }
                    }
                }
                return Ok(fallback_results);
            }
            Err(failure) => return Err(runtime_failure_to_agent_error(failure)),
        };
        if handles.len() != prepared.len() {
            return Err(AgentError::new(
                "agent.tool_failed",
                format!(
                    "PTC batch submitted {} tasks but received {} handles",
                    prepared.len(),
                    handles.len()
                ),
            ));
        }

        let wait_timeout = Duration::from_secs(120);
        let deadline = Instant::now() + wait_timeout;
        enum WaitSlot {
            Outcome(AgentResult<TaskOutcome>),
            GivenUp(AgentError),
        }
        let outcomes: Vec<WaitSlot> = std::thread::scope(|scope| {
            let join_handles: Vec<_> = handles
                .iter()
                .map(|handle| {
                    let client = self.client.clone();
                    scope.spawn(move || loop {
                        let now = Instant::now();
                        if now >= deadline {
                            break WaitSlot::GivenUp(AgentError::new(
                                TIMED_OUT,
                                "PTC parallel child tool timed out",
                            ));
                        }
                        if self.stopped.as_ref().is_some_and(|stopped| stopped()) {
                            // The batch is not awaited by the program's task, which would cancel it.
                            let _ = client.cancel_task(handle);
                            break WaitSlot::GivenUp(AgentError::new(
                                CANCELLED,
                                "PTC parallel child tool was stopped",
                            ));
                        }
                        let remaining = deadline
                            .saturating_duration_since(now)
                            .min(STOP_CHECK_INTERVAL);
                        let probe_started = Instant::now();
                        match client.wait_outcome(handle, Some(remaining)) {
                            Ok(Some(outcome)) => break WaitSlot::Outcome(Ok(outcome)),
                            Ok(None) => {
                                // Keep waiting concurrently instead of cancelling/downgrading on early NotReady.
                                if probe_started.elapsed() < Duration::from_millis(5) {
                                    std::thread::sleep(Duration::from_millis(10).min(remaining));
                                }
                            }
                            Err(failure) => {
                                break WaitSlot::Outcome(Err(runtime_failure_to_agent_error(
                                    failure,
                                )));
                            }
                        }
                    })
                })
                .collect();
            join_handles
                .into_iter()
                .map(|jh| {
                    jh.join().unwrap_or_else(|_| {
                        WaitSlot::Outcome(Err(AgentError::new(
                            "agent.tool_failed",
                            "PTC parallel worker thread panicked",
                        )))
                    })
                })
                .collect()
        });

        Ok(outcomes
            .into_iter()
            .map(|slot| match slot {
                WaitSlot::Outcome(outcome_res) => decode_child_outcome(outcome_res?),
                WaitSlot::GivenUp(err) => Err(err),
            })
            .collect())
    }
}

fn target_payload(
    descriptor: &AgentToolDescriptor,
    request: &AgentToolExecuteRequest,
) -> AgentResult<Value> {
    match descriptor.target_payload_mode {
        ToolTargetPayloadMode::RawInput => Ok(request.input.clone()),
        ToolTargetPayloadMode::ExecutionRequest => {
            serde_json::to_value(request).map_err(|err| AgentError::invalid_input(err.to_string()))
        }
    }
}

fn runtime_failure_to_agent_error(failure: RuntimeFailure) -> AgentError {
    let error = failure.error();
    let message = match error.evidence.get("message") {
        Some(ScalarValue::String(msg)) => msg.clone(),
        _ => error.route.clone(),
    };
    AgentError::new(error.code.clone(), message)
}

fn decode_child_outcome(outcome: TaskOutcome) -> AgentResult<Value> {
    match outcome {
        TaskOutcome::Completed {
            output: Some(output),
            ..
        } => Ok(output),
        TaskOutcome::Completed {
            output: None,
            output_ref: Some(output_ref),
            ..
        } => Ok(json!({ "output_ref": output_ref.to_string() })),
        TaskOutcome::Completed { .. } => Err(AgentError::new(
            "agent.result_missing",
            "tool target completed without a business result",
        )),
        TaskOutcome::Failed { error, .. } => {
            let message = match error.evidence.get("message") {
                Some(ScalarValue::String(msg)) => msg.clone(),
                _ => error.route.clone(),
            };
            Err(AgentError::new(error.code, message))
        }
        TaskOutcome::Cancelled { .. } => {
            Err(AgentError::new(CANCELLED, "tool target was cancelled"))
        }
        other => Err(AgentError::new(
            "agent.tool.target_failed",
            format!("tool target did not complete: {other:?}"),
        )),
    }
}
