use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Instant;

use lilia_plugin_workspace::WorkspaceSandbox;
use mutsuki_agent_contracts::{
    AgentError, AgentPermissionMode, AgentResult, AgentToolApproval, AgentToolDescriptor,
    AgentToolExecuteRequest, AgentToolExecution, PermissionDecision, PermissionDecisionKind,
    PermissionRequest, ToolSideEffect,
};
use mutsuki_agent_services::ToolRegistry;
use mutsuki_runtime_contracts::{
    RefId, ResourceAccess, ResourceId, ResourceLifetime, ResourceRef, ResourceSealState,
    ResourceSemantic,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::program::{
    PtcCallSpec, PtcProgram, PtcStep, lookup_step_value, resolve_subpath, substitute_template,
};

/// Default maximum number of steps/tool calls permitted in a single PTC execution.
pub const DEFAULT_MAX_STEPS: usize = 32;
/// Default maximum number of concurrent/batched tool calls in a parallel step or batch.
pub const DEFAULT_MAX_PARALLEL_CALLS: usize = 8;
/// Default maximum inline serialized output bytes before truncation.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Default serialized output threshold above which output spills atomically to `artifacts_dir`.
pub const DEFAULT_ARTIFACT_SPILL_BYTES: usize = 32 * 1024;
/// Default QuickJS heap memory ceiling (32 MiB).
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 32 * 1024 * 1024;
/// Default QuickJS JS stack ceiling (512 KiB).
pub const DEFAULT_MAX_STACK_BYTES: usize = 512 * 1024;
/// Default QuickJS script execution timeout (15 seconds).
pub const DEFAULT_SCRIPT_TIMEOUT_MS: u64 = 15_000;

/// Decision returned by a [`PtcToolHook`] before executing a child tool call inside PTC.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PtcHookDecision {
    Allow,
    ModifyInput { input: Value },
    Ask { reason: String },
    Deny { reason: String },
}

/// Optional lifecycle hook interceptor invoked on every child tool call dispatched by PTC.
pub trait PtcToolHook: Send + Sync {
    fn before_tool_call(
        &self,
        tool_name: &str,
        input: &Value,
        session_id: Option<&str>,
    ) -> Result<PtcHookDecision, PtcError>;

    /// Called right before a call runs, once every call it depends on was allowed too. One of
    /// [`Self::after_tool_call`], [`Self::on_tool_failure`] and [`Self::on_abandoned`] follows,
    /// unless it fails.
    fn before_run(
        &self,
        _tool_name: &str,
        _input: &Value,
        _session_id: Option<&str>,
    ) -> Result<(), PtcError> {
        Ok(())
    }

    fn after_tool_call(
        &self,
        _tool_name: &str,
        _input: &Value,
        _output: &Value,
        _session_id: Option<&str>,
    ) -> Result<(), PtcError> {
        Ok(())
    }

    fn on_tool_failure(
        &self,
        _tool_name: &str,
        _input: &Value,
        _error: &AgentError,
        _session_id: Option<&str>,
    ) {
    }

    /// The program ended before the call did, which may or may not have had its effect.
    fn on_abandoned(&self, _tool_name: &str, _input: &Value, _session_id: Option<&str>) {}
}

/// Optional resolver returning the allowed tool names for a PTC session (when `Some`, child
/// tool calls outside this set are rejected even if registered globally).
pub type PtcAllowedToolsResolver =
    Arc<dyn Fn(Option<&str>) -> Option<BTreeSet<String>> + Send + Sync>;

/// Tells whether a program has to stop. Asked every few milliseconds.
pub type PtcStopCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// Gives a program that starts in a session the check that ends it when the user stops the turn.
pub type PtcStopResolver = Arc<dyn Fn(&str) -> PtcStopCheck + Send + Sync>;

/// Configuration for the LiliaCode embedded QuickJS & structured PTC evaluator and Mutsuki plugin.
#[derive(Clone, Serialize, Deserialize)]
pub struct PtcPluginConfig {
    pub max_steps: usize,
    pub max_parallel_calls: usize,
    pub max_output_bytes: usize,
    pub artifact_spill_bytes: usize,
    #[serde(default = "default_max_memory_bytes")]
    pub max_memory_bytes: usize,
    #[serde(default = "default_max_stack_bytes")]
    pub max_stack_bytes: usize,
    #[serde(default = "default_script_timeout_ms")]
    pub script_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_dir: Option<PathBuf>,
    #[serde(skip)]
    pub hook: Option<Arc<dyn PtcToolHook>>,
    #[serde(skip)]
    pub allowed_tools_resolver: Option<PtcAllowedToolsResolver>,
    #[serde(skip)]
    pub session_allowed_tools_resolver: Option<PtcAllowedToolsResolver>,
    #[serde(skip)]
    pub stop_resolver: Option<PtcStopResolver>,
}

impl std::fmt::Debug for PtcPluginConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtcPluginConfig")
            .field("max_steps", &self.max_steps)
            .field("max_parallel_calls", &self.max_parallel_calls)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("artifact_spill_bytes", &self.artifact_spill_bytes)
            .field("max_memory_bytes", &self.max_memory_bytes)
            .field("max_stack_bytes", &self.max_stack_bytes)
            .field("script_timeout_ms", &self.script_timeout_ms)
            .field("artifacts_dir", &self.artifacts_dir)
            .field("has_hook", &self.hook.is_some())
            .field(
                "has_allowed_tools_resolver",
                &self.allowed_tools_resolver.is_some(),
            )
            .field(
                "has_session_allowed_tools_resolver",
                &self.session_allowed_tools_resolver.is_some(),
            )
            .finish()
    }
}

impl PartialEq for PtcPluginConfig {
    fn eq(&self, other: &Self) -> bool {
        self.max_steps == other.max_steps
            && self.max_parallel_calls == other.max_parallel_calls
            && self.max_output_bytes == other.max_output_bytes
            && self.artifact_spill_bytes == other.artifact_spill_bytes
            && self.max_memory_bytes == other.max_memory_bytes
            && self.max_stack_bytes == other.max_stack_bytes
            && self.script_timeout_ms == other.script_timeout_ms
            && self.artifacts_dir == other.artifacts_dir
    }
}

impl Eq for PtcPluginConfig {}

impl Default for PtcPluginConfig {
    fn default() -> Self {
        Self {
            max_steps: DEFAULT_MAX_STEPS,
            max_parallel_calls: DEFAULT_MAX_PARALLEL_CALLS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            artifact_spill_bytes: DEFAULT_ARTIFACT_SPILL_BYTES,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            max_stack_bytes: DEFAULT_MAX_STACK_BYTES,
            script_timeout_ms: DEFAULT_SCRIPT_TIMEOUT_MS,
            artifacts_dir: None,
            hook: None,
            allowed_tools_resolver: None,
            session_allowed_tools_resolver: None,
            stop_resolver: None,
        }
    }
}

impl PtcPluginConfig {
    /// Creates a configuration with conservative default execution, memory, timeout, and output limits.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_steps(mut self, max_steps: usize) -> Self {
        self.max_steps = max_steps;
        self
    }

    pub fn with_max_parallel_calls(mut self, max_parallel_calls: usize) -> Self {
        self.max_parallel_calls = max_parallel_calls;
        self
    }

    pub fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    pub fn with_artifact_spill_bytes(mut self, artifact_spill_bytes: usize) -> Self {
        self.artifact_spill_bytes = artifact_spill_bytes;
        self
    }

    pub fn with_max_memory_bytes(mut self, max_memory_bytes: usize) -> Self {
        self.max_memory_bytes = max_memory_bytes;
        self
    }

    pub fn with_max_stack_bytes(mut self, max_stack_bytes: usize) -> Self {
        self.max_stack_bytes = max_stack_bytes;
        self
    }

    pub fn with_script_timeout_ms(mut self, script_timeout_ms: u64) -> Self {
        self.script_timeout_ms = script_timeout_ms;
        self
    }

    pub fn with_artifacts_dir(mut self, artifacts_dir: impl Into<PathBuf>) -> Self {
        self.artifacts_dir = Some(artifacts_dir.into());
        self
    }

    pub fn with_hook(mut self, hook: Arc<dyn PtcToolHook>) -> Self {
        self.hook = Some(hook);
        self
    }

    pub fn with_allowed_tools_resolver(mut self, resolver: PtcAllowedToolsResolver) -> Self {
        self.allowed_tools_resolver = Some(resolver);
        self
    }

    pub fn with_session_allowed_tools_resolver(
        mut self,
        resolver: PtcAllowedToolsResolver,
    ) -> Self {
        self.session_allowed_tools_resolver = Some(resolver);
        self
    }

    pub fn with_stop_resolver(mut self, resolver: PtcStopResolver) -> Self {
        self.stop_resolver = Some(resolver);
        self
    }
}

/// Code of a call or program that was stopped from outside.
pub(crate) const CANCELLED: &str = "agent.cancelled";
pub(crate) const TIMED_OUT: &str = "agent.timeout";

/// Structured errors produced by `lilia-plugin-ptc`.
#[derive(Debug, Error)]
pub enum PtcError {
    #[error("invalid PTC program: {0}")]
    InvalidProgram(String),
    #[error("PTC JavaScript sandbox error: {0}")]
    ScriptError(String),
    #[error("PTC script execution timed out after {timeout_ms}ms")]
    ExecutionTimeout { timeout_ms: u64 },
    #[error("the program was stopped together with its turn")]
    Stopped,
    #[error("PTC script exceeded QuickJS memory limit ({limit_bytes} bytes)")]
    MemoryLimitExceeded { limit_bytes: usize },
    #[error("PTC program step count {steps} exceeds limit {max_steps}")]
    StepLimitExceeded { steps: usize, max_steps: usize },
    #[error("PTC parallel call count {calls} exceeds limit {max_parallel_calls}")]
    ParallelLimitExceeded {
        calls: usize,
        max_parallel_calls: usize,
    },
    #[error("recursive PTC invocation of `{tool}` is forbidden")]
    RecursionForbidden { tool: String },
    #[error("unknown tool `{tool}`")]
    UnknownTool { tool: String },
    #[error("tool `{tool}` is not allowed in the active profile")]
    ToolNotAllowed { tool: String },
    #[error("tool `{tool}` is not a routed tool")]
    NonRoutedTool { tool: String },
    #[error("tool `{tool}` is blocked by read-only policy")]
    ReadOnlyBlocked { tool: String },
    #[error(
        "{}; call `{tool}` on its own so that the user can approve it",
        reason.as_deref().unwrap_or("a program cannot run this call without approval")
    )]
    ApprovalRequired {
        tool: String,
        reason: Option<String>,
    },
    #[error("tool `{tool}` approval was `{decision:?}`, expected Approved")]
    ApprovalDenied {
        tool: String,
        decision: PermissionDecisionKind,
    },
    #[error("invalid approval binding for `{tool}`: {reason}")]
    InvalidApprovalBinding { tool: String, reason: String },
    #[error("hook denied child tool `{tool}`: {reason}")]
    HookDenied { tool: String, reason: String },
    #[error("PTC template resolution failed: {0}")]
    TemplateError(String),
    #[error("child tool `{tool}` failed ({code}): {message}")]
    ToolExecutionFailed {
        tool: String,
        code: String,
        message: String,
    },
    #[error("PTC serialization error: {0}")]
    Serialization(String),
    #[error("PTC I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl PtcError {
    /// Returns a stable machine-readable error code aligned with Mutsuki conventions.
    pub fn code(&self) -> &str {
        match self {
            Self::InvalidProgram(_) => "ptc.invalid_program",
            Self::ScriptError(_) => "ptc.script_error",
            Self::ExecutionTimeout { .. } => "ptc.execution_timeout",
            Self::Stopped => CANCELLED,
            Self::MemoryLimitExceeded { .. } => "ptc.memory_limit_exceeded",
            Self::StepLimitExceeded { .. } => "ptc.step_limit_exceeded",
            Self::ParallelLimitExceeded { .. } => "ptc.parallel_limit_exceeded",
            Self::RecursionForbidden { .. } => "ptc.recursion_forbidden",
            Self::UnknownTool { .. } => "agent.not_found",
            Self::ToolNotAllowed { .. } => "agent.permission.denied",
            Self::NonRoutedTool { .. } => "ptc.non_routed_tool",
            Self::ReadOnlyBlocked { .. } => "agent.permission.read_only",
            Self::ApprovalRequired { .. } => "agent.approval_required",
            Self::ApprovalDenied { .. } => "agent.permission.denied",
            Self::InvalidApprovalBinding { .. } => "agent.approval.invalid_binding",
            Self::HookDenied { .. } => "ptc.hook_denied",
            Self::TemplateError(_) => "ptc.template_error",
            Self::ToolExecutionFailed { code, .. } => code.as_str(),
            Self::Serialization(_) => "ptc.serialization",
            Self::Io(_) => "ptc.io",
        }
    }

    /// Converts this error into a Mutsuki [`AgentError`].
    pub fn into_agent_error(self) -> AgentError {
        let code = self.code().to_owned();
        let message = match &self {
            Self::ApprovalRequired { tool, .. } => {
                format!("{self} (approval_required=true, tool={tool})")
            }
            _ => self.to_string(),
        };
        AgentError::new(code, message)
    }
}

/// Caller execution context supplied to [`evaluate_program`] and [`crate::sandbox::evaluate_script`].
#[derive(Clone, Default)]
pub struct PtcEvalOptions {
    pub session_id: Option<String>,
    pub permission_mode: AgentPermissionMode,
    pub approvals: Vec<AgentToolApproval>,
    pub context: Option<Value>,
    pub hook: Option<Arc<dyn PtcToolHook>>,
    pub allowed_tools: Option<BTreeSet<String>>,
    /// Tools explicitly allowed for the active session (propagated to child calls).
    pub session_allowed_tools: BTreeSet<String>,
    /// Pre-approved side-effect scopes (e.g. `"workspace_write"`, `"external_read"`, `"*"`).
    pub preapproved_scopes: BTreeSet<String>,
    pub stopped: Option<PtcStopCheck>,
}

impl PtcEvalOptions {
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.as_ref().is_some_and(|stopped| stopped())
    }
}

impl std::fmt::Debug for PtcEvalOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtcEvalOptions")
            .field("session_id", &self.session_id)
            .field("permission_mode", &self.permission_mode)
            .field("approvals", &self.approvals)
            .field("context", &self.context)
            .field("has_hook", &self.hook.is_some())
            .field(
                "allowed_tools_count",
                &self.allowed_tools.as_ref().map(BTreeSet::len),
            )
            .field(
                "session_allowed_tools_count",
                &self.session_allowed_tools.len(),
            )
            .field("preapproved_scopes_count", &self.preapproved_scopes.len())
            .finish()
    }
}

/// Result returned by executing a PTC script or structured [`PtcProgram`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PtcExecutionResult {
    pub steps_executed: usize,
    pub tool_calls_executed: usize,
    pub parallel_batches: usize,
    pub final_output: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_ref: Option<ResourceRef>,
    pub truncated: bool,
    pub duration_ms: u64,
}

/// Boxed future returned by [`PtcToolDispatcher`].
pub type PtcDispatchFuture<'a> = Pin<Box<dyn Future<Output = AgentResult<Value>> + Send + 'a>>;

/// Async dispatch boundary for executing validated child Mutsuki tools.
pub trait PtcToolDispatcher: Send + Sync {
    /// Dispatches a single validated child tool call.
    fn call_tool<'a>(
        &'a self,
        descriptor: &'a AgentToolDescriptor,
        request: AgentToolExecuteRequest,
    ) -> PtcDispatchFuture<'a>;

    /// Dispatches a batch concurrently and settles every child call independently without aborting
    /// sibling results on a single tool error (supports JS `Promise.allSettled`).
    fn call_batch_settled<'a>(
        &'a self,
        calls: Vec<(AgentToolDescriptor, AgentToolExecuteRequest)>,
    ) -> Pin<Box<dyn Future<Output = Vec<AgentResult<Value>>> + Send + 'a>> {
        Box::pin(async move {
            let mut futs = Vec::with_capacity(calls.len());
            for (descriptor, request) in calls {
                futs.push(
                    Box::pin(async move { self.call_tool(&descriptor, request).await })
                        as PtcDispatchFuture<'_>,
                );
            }
            JoinAllSettledResults::new(futs).await
        })
    }
}

/// Polls all child tool futures concurrently and preserves per-slot outcomes.
struct JoinAllSettledResults<'a> {
    futures: Vec<Option<PtcDispatchFuture<'a>>>,
    results: Vec<Option<AgentResult<Value>>>,
}

impl<'a> JoinAllSettledResults<'a> {
    fn new(futures: Vec<PtcDispatchFuture<'a>>) -> Self {
        let len = futures.len();
        Self {
            futures: futures.into_iter().map(Some).collect(),
            results: (0..len).map(|_| None).collect(),
        }
    }
}

impl Future for JoinAllSettledResults<'_> {
    type Output = Vec<AgentResult<Value>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let mut all_ready = true;
        for idx in 0..this.futures.len() {
            if let Some(fut) = this.futures[idx].as_mut() {
                match fut.as_mut().poll(cx) {
                    Poll::Ready(res) => {
                        this.results[idx] = Some(res);
                        this.futures[idx] = None;
                    }
                    Poll::Pending => {
                        all_ready = false;
                    }
                }
            }
        }
        if all_ready {
            let outputs = this
                .results
                .iter_mut()
                .map(|slot| {
                    slot.take().unwrap_or_else(|| {
                        Err(AgentError::new("agent.result_missing", "missing batch slot"))
                    })
                })
                .collect();
            Poll::Ready(outputs)
        } else {
            Poll::Pending
        }
    }
}

/// Returns `true` if the tool name or protocol would cause recursive PTC execution.
pub fn is_forbidden_ptc_tool(tool_name: &str, target_protocol_id: &str) -> bool {
    let trimmed = tool_name.trim();
    trimmed == crate::tools::PTC_TOOL_NAME
        || trimmed.starts_with("ptc.")
        || target_protocol_id.trim() == crate::tools::PTC_TOOL_PROTOCOL
}

/// Evaluates a typed [`PtcProgram`] purely in-process against `registry` and `dispatcher`.
pub async fn evaluate_program(
    program: &PtcProgram,
    registry: &ToolRegistry,
    dispatcher: &dyn PtcToolDispatcher,
    config: &PtcPluginConfig,
    options: &PtcEvalOptions,
) -> Result<PtcExecutionResult, PtcError> {
    let started = Instant::now();
    if program.steps.is_empty() {
        return Err(PtcError::InvalidProgram(
            "program must contain at least one step".to_owned(),
        ));
    }

    let max_steps = program
        .max_steps
        .map_or(config.max_steps, |limit| limit.min(config.max_steps));
    if max_steps == 0 || program.steps.len() > max_steps {
        return Err(PtcError::StepLimitExceeded {
            steps: program.steps.len(),
            max_steps,
        });
    }

    let max_parallel_calls = program
        .max_parallel_calls
        .map_or(config.max_parallel_calls, |limit| {
            limit.min(config.max_parallel_calls)
        });
    if max_parallel_calls == 0 {
        return Err(PtcError::InvalidProgram(
            "max_parallel_calls must be greater than zero".to_owned(),
        ));
    }

    let max_output_bytes = program
        .max_output_bytes
        .map_or(config.max_output_bytes, |limit| {
            limit.min(config.max_output_bytes)
        });
    if max_output_bytes == 0 {
        return Err(PtcError::InvalidProgram(
            "max_output_bytes must be greater than zero".to_owned(),
        ));
    }

    validate_unique_step_ids(&program.steps)?;
    let active_hook = options.hook.as_deref().or(config.hook.as_deref());

    let mut step_outputs: BTreeMap<String, Value> = BTreeMap::new();
    let mut call_outputs: BTreeMap<String, Value> = BTreeMap::new();
    let mut steps_executed = 0usize;
    let mut tool_calls_executed = 0usize;
    let mut parallel_batches = 0usize;
    let mut last_output = Value::Null;

    for step in &program.steps {
        if options.is_stopped() {
            return Err(PtcError::Stopped);
        }
        let output = match step {
            PtcStep::Call { id: _, tool, input } => {
                let (descriptor, approval) = authorize_tool(tool, registry, options)?;
                let mut resolved_input =
                    substitute_template(input, &step_outputs, &call_outputs, None)
                        .map_err(PtcError::TemplateError)?;
                resolved_input = apply_pre_hook(active_hook, &descriptor, resolved_input, options)?;
                let request = build_child_request(&descriptor, resolved_input, approval, options);
                let result = run_all(
                    vec![(descriptor, request)],
                    dispatcher,
                    active_hook,
                    options,
                )
                .await?
                .remove(0);
                tool_calls_executed += 1;
                result
            }
            PtcStep::Parallel { id, calls } => {
                if calls.is_empty() {
                    return Err(PtcError::InvalidProgram(format!(
                        "parallel step `{id}` must contain at least one call"
                    )));
                }
                if calls.len() > max_parallel_calls {
                    return Err(PtcError::ParallelLimitExceeded {
                        calls: calls.len(),
                        max_parallel_calls,
                    });
                }
                let prepared = prepare_parallel_calls(
                    calls,
                    registry,
                    options,
                    active_hook,
                    &step_outputs,
                    &call_outputs,
                )?;
                let batch_results = run_all(prepared, dispatcher, active_hook, options).await?;
                tool_calls_executed += calls.len();
                parallel_batches += 1;

                for (spec, output) in calls.iter().zip(batch_results.iter()) {
                    if spec.id != *id {
                        call_outputs.insert(spec.id.clone(), output.clone());
                    }
                }
                Value::Array(batch_results)
            }
            PtcStep::Map {
                id,
                from_step,
                pointer,
                tool,
                input_template,
                max_items,
            } => {
                let (descriptor, approval) = authorize_tool(tool, registry, options)?;
                let source = resolve_array_source(
                    id,
                    from_step,
                    pointer.as_deref(),
                    &step_outputs,
                    &call_outputs,
                )?;
                let slice_len = match max_items {
                    Some(limit) => source.len().min(*limit),
                    None => source.len(),
                };
                let mut mapped = Vec::with_capacity(slice_len);
                let mut prepared_all = Vec::with_capacity(slice_len);
                for item in &source[..slice_len] {
                    let mut resolved_input = substitute_template(
                        input_template,
                        &step_outputs,
                        &call_outputs,
                        Some(item),
                    )
                    .map_err(PtcError::TemplateError)?;
                    resolved_input =
                        apply_pre_hook(active_hook, &descriptor, resolved_input, options)?;
                    prepared_all.push((
                        descriptor.clone(),
                        build_child_request(&descriptor, resolved_input, approval.clone(), options),
                    ));
                }
                for chunk in prepared_all.chunks(max_parallel_calls) {
                    let batch_results =
                        run_all(chunk.to_vec(), dispatcher, active_hook, options).await?;
                    tool_calls_executed += batch_results.len();
                    parallel_batches += 1;
                    mapped.extend(batch_results);
                }
                Value::Array(mapped)
            }
            PtcStep::Filter {
                id,
                from_step,
                pointer,
                field,
                contains,
                equals,
            } => {
                let source = resolve_array_source(
                    id,
                    from_step,
                    pointer.as_deref(),
                    &step_outputs,
                    &call_outputs,
                )?;
                let filtered = evaluate_filter(
                    source,
                    field.as_deref(),
                    contains.as_deref(),
                    equals.as_ref(),
                );
                Value::Array(filtered)
            }
            PtcStep::Project {
                id,
                from_step,
                fields,
                limit,
            } => {
                let source = lookup_step_value(from_step, &step_outputs, &call_outputs)
                    .ok_or_else(|| {
                        PtcError::InvalidProgram(format!(
                            "step `{id}` references unknown step `{from_step}`"
                        ))
                    })?;
                evaluate_project(id, source, fields, *limit)?
            }
        };

        steps_executed += 1;
        last_output = output.clone();
        step_outputs.insert(step.id().to_owned(), output);
    }

    let (final_output, artifact_path, artifact_ref, truncated) =
        finalize_output(last_output, config, max_output_bytes)?;

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(PtcExecutionResult {
        steps_executed,
        tool_calls_executed,
        parallel_batches,
        final_output,
        logs: Vec::new(),
        artifact_path,
        artifact_ref,
        truncated,
        duration_ms,
    })
}

fn validate_unique_step_ids(steps: &[PtcStep]) -> Result<(), PtcError> {
    let mut seen = BTreeSet::new();
    for step in steps {
        let id = step.id().trim();
        if id.is_empty() {
            return Err(PtcError::InvalidProgram(
                "step id must not be empty".to_owned(),
            ));
        }
        if !seen.insert(id.to_owned()) {
            return Err(PtcError::InvalidProgram(format!(
                "duplicate step id `{id}`"
            )));
        }
    }
    Ok(())
}

fn prepare_parallel_calls(
    calls: &[PtcCallSpec],
    registry: &ToolRegistry,
    options: &PtcEvalOptions,
    hook: Option<&dyn PtcToolHook>,
    step_outputs: &BTreeMap<String, Value>,
    call_outputs: &BTreeMap<String, Value>,
) -> Result<Vec<(AgentToolDescriptor, AgentToolExecuteRequest)>, PtcError> {
    let mut seen_call_ids = BTreeSet::new();
    let mut prepared = Vec::with_capacity(calls.len());
    for spec in calls {
        if spec.id.trim().is_empty() {
            return Err(PtcError::InvalidProgram(
                "parallel call id must not be empty".to_owned(),
            ));
        }
        if !seen_call_ids.insert(spec.id.clone()) {
            return Err(PtcError::InvalidProgram(format!(
                "duplicate parallel call id `{}`",
                spec.id
            )));
        }
        let (descriptor, approval) = authorize_tool(&spec.tool, registry, options)?;
        let mut resolved_input = substitute_template(&spec.input, step_outputs, call_outputs, None)
            .map_err(PtcError::TemplateError)?;
        resolved_input = apply_pre_hook(hook, &descriptor, resolved_input, options)?;
        let request = build_child_request(&descriptor, resolved_input, approval, options);
        prepared.push((descriptor, request));
    }
    Ok(prepared)
}

pub(crate) fn apply_pre_hook(
    hook: Option<&dyn PtcToolHook>,
    descriptor: &AgentToolDescriptor,
    input: Value,
    options: &PtcEvalOptions,
) -> Result<Value, PtcError> {
    let Some(hook) = hook else {
        return Ok(input);
    };
    match hook.before_tool_call(&descriptor.name, &input, options.session_id.as_deref())? {
        PtcHookDecision::Allow => Ok(input),
        PtcHookDecision::ModifyInput { input: modified } => Ok(modified),
        // What lets a program write at all does not answer a question about one of its calls.
        PtcHookDecision::Ask { reason } => Err(PtcError::ApprovalRequired {
            tool: descriptor.name.clone(),
            reason: Some(reason),
        }),
        PtcHookDecision::Deny { reason } => Err(PtcError::HookDenied {
            tool: descriptor.name.clone(),
            reason,
        }),
    }
}

pub(crate) type PreparedCall = (AgentToolDescriptor, AgentToolExecuteRequest);

/// The calls whose end the hook has not heard of. Those left when it is dropped are abandoned.
struct OpenCalls<'a> {
    hook: Option<&'a dyn PtcToolHook>,
    session_id: Option<&'a str>,
    calls: Vec<Option<(String, Value)>>,
}

impl Drop for OpenCalls<'_> {
    fn drop(&mut self) {
        if let Some(hook) = self.hook {
            for (tool, input) in self.calls.iter().flatten() {
                hook.on_abandoned(tool, input, self.session_id);
            }
        }
    }
}

/// Runs allowed calls beside each other. Each has its own result and tells the hook about it, so
/// that one that fails hides nothing about the others.
pub(crate) async fn run_calls(
    calls: Vec<PreparedCall>,
    dispatcher: &dyn PtcToolDispatcher,
    hook: Option<&dyn PtcToolHook>,
    options: &PtcEvalOptions,
) -> Vec<Result<Value, PtcError>> {
    let session_id = options.session_id.as_deref();
    let mut results: Vec<Result<Value, PtcError>> = Vec::with_capacity(calls.len());
    let mut open = OpenCalls {
        hook,
        session_id,
        calls: Vec::with_capacity(calls.len()),
    };
    let mut started = Vec::with_capacity(calls.len());
    for (index, (descriptor, request)) in calls.into_iter().enumerate() {
        if let Some(hook) = hook
            && let Err(error) = hook.before_run(&descriptor.name, &request.input, session_id)
        {
            results.push(Err(error));
            open.calls.push(None);
            continue;
        }
        results.push(Err(PtcError::Stopped));
        open.calls
            .push(Some((descriptor.name.clone(), request.input.clone())));
        started.push((index, (descriptor, request)));
    }
    let (indices, started): (Vec<usize>, Vec<PreparedCall>) = started.into_iter().unzip();
    if started.is_empty() {
        return results;
    }
    let outcomes = dispatcher.call_batch_settled(started).await;
    for (index, outcome) in indices.into_iter().zip(outcomes) {
        if let Err(error) = &outcome
            && [CANCELLED, TIMED_OUT].contains(&error.code.as_str())
        {
            // Left open: it may still have its effect.
            results[index] = Err(tool_failure(&open.calls[index], error));
            continue;
        }
        let call = open.calls[index].take();
        results[index] = match (outcome, &call, hook) {
            (Ok(output), Some((tool, input)), Some(hook)) => hook
                .after_tool_call(tool, input, &output, session_id)
                .map(|()| output),
            (Ok(output), ..) => Ok(output),
            (Err(error), ..) => {
                if let (Some((tool, input)), Some(hook)) = (&call, hook) {
                    hook.on_tool_failure(tool, input, &error, session_id);
                }
                Err(tool_failure(&call, &error))
            }
        };
    }
    results
}

fn tool_failure(call: &Option<(String, Value)>, error: &AgentError) -> PtcError {
    PtcError::ToolExecutionFailed {
        tool: call
            .as_ref()
            .map(|(tool, _)| tool.clone())
            .unwrap_or_default(),
        code: error.code.clone(),
        message: error.message.clone(),
    }
}

/// All outputs, or the first error once every call has ended.
pub(crate) async fn run_all(
    calls: Vec<PreparedCall>,
    dispatcher: &dyn PtcToolDispatcher,
    hook: Option<&dyn PtcToolHook>,
    options: &PtcEvalOptions,
) -> Result<Vec<Value>, PtcError> {
    run_calls(calls, dispatcher, hook, options)
        .await
        .into_iter()
        .collect()
}

pub(crate) fn authorize_tool(
    tool_name: &str,
    registry: &ToolRegistry,
    options: &PtcEvalOptions,
) -> Result<(AgentToolDescriptor, Option<AgentToolApproval>), PtcError> {
    if tool_name.trim().starts_with("__lilia.") {
        return Err(PtcError::UnknownTool {
            tool: tool_name.to_owned(),
        });
    }
    if is_forbidden_ptc_tool(tool_name, "") {
        return Err(PtcError::RecursionForbidden {
            tool: tool_name.to_owned(),
        });
    }
    let descriptor = registry.get(tool_name).map_err(|_| PtcError::UnknownTool {
        tool: tool_name.to_owned(),
    })?;
    if is_forbidden_ptc_tool(&descriptor.name, &descriptor.target_protocol_id) {
        return Err(PtcError::RecursionForbidden {
            tool: descriptor.name,
        });
    }
    if !matches!(descriptor.execution, AgentToolExecution::Routed) {
        return Err(PtcError::NonRoutedTool {
            tool: descriptor.name,
        });
    }
    if let Some(allowed) = &options.allowed_tools
        && !allowed.contains(&descriptor.name)
    {
        return Err(PtcError::ToolNotAllowed {
            tool: descriptor.name,
        });
    }

    let needs_explicit_approval = descriptor.requires_approval
        || matches!(
            descriptor.side_effect,
            ToolSideEffect::WorkspaceWrite | ToolSideEffect::ExternalWrite
        );
    if !needs_explicit_approval {
        return Ok((descriptor, None));
    }

    if options.permission_mode == AgentPermissionMode::ReadOnly && descriptor.side_effect.is_write()
    {
        return Err(PtcError::ReadOnlyBlocked {
            tool: descriptor.name,
        });
    }

    match find_valid_approval(&descriptor, options) {
        Ok(approval) => Ok((descriptor, Some(approval))),
        Err(PtcError::ApprovalRequired { .. }) if is_preapproved_tool(&descriptor, options) => {
            let approval = mint_propagated_approval(&descriptor, options);
            Ok((descriptor, Some(approval)))
        }
        Err(err) => Err(err),
    }
}

static PROPAGATED_APPROVAL_SEQ: AtomicU64 = AtomicU64::new(1);

fn is_preapproved_tool(descriptor: &AgentToolDescriptor, options: &PtcEvalOptions) -> bool {
    if options.permission_mode == AgentPermissionMode::Full {
        return true;
    }
    if matches_tool_or_wildcard(&options.session_allowed_tools, &descriptor.name) {
        return true;
    }
    if matches_scope(&options.preapproved_scopes, descriptor.side_effect) {
        return true;
    }
    if let Some(context) = options.context.as_ref() {
        let ctx_allowed = extract_context_string_set(context, "session_allowed_tools");
        if matches_tool_or_wildcard(&ctx_allowed, &descriptor.name) {
            return true;
        }
        let ctx_scopes = extract_context_string_set(context, "preapproved_scopes");
        if matches_scope(&ctx_scopes, descriptor.side_effect) {
            return true;
        }
    }
    false
}

pub(crate) fn extract_context_string_set(context: &Value, key: &str) -> BTreeSet<String> {
    context
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn matches_tool_or_wildcard(allowed: &BTreeSet<String>, tool_name: &str) -> bool {
    if allowed.contains(tool_name) || allowed.contains("*") {
        return true;
    }
    allowed.iter().any(|pattern| {
        pattern.strip_suffix(".*").is_some_and(|prefix| {
            tool_name.starts_with(prefix) && tool_name[prefix.len()..].starts_with('.')
        })
    })
}

fn matches_scope(scopes: &BTreeSet<String>, side_effect: ToolSideEffect) -> bool {
    if scopes.contains("*") {
        return true;
    }
    let key = match side_effect {
        ToolSideEffect::None => "none",
        ToolSideEffect::WorkspaceRead => "workspace_read",
        ToolSideEffect::WorkspaceWrite => "workspace_write",
        ToolSideEffect::ExternalRead => "external_read",
        ToolSideEffect::ExternalWrite => "external_write",
    };
    scopes.iter().any(|scope| {
        scope.eq_ignore_ascii_case(key) || scope.eq_ignore_ascii_case(&format!("{side_effect:?}"))
    })
}

fn mint_propagated_approval(
    descriptor: &AgentToolDescriptor,
    options: &PtcEvalOptions,
) -> AgentToolApproval {
    let seq = PROPAGATED_APPROVAL_SEQ.fetch_add(1, Ordering::Relaxed);
    let session_id = options
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ptc-session")
        .to_owned();
    let turn_id = options
        .context
        .as_ref()
        .and_then(|ctx| ctx.get("turn_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ptc-delegated")
        .to_owned();
    let action_id = format!("ptc-approved-{seq}");
    AgentToolApproval {
        request: PermissionRequest {
            session_id: session_id.clone(),
            turn_id: turn_id.clone(),
            action_id: action_id.clone(),
            tool: descriptor.name.clone(),
            side_effect: descriptor.side_effect,
            summary: format!("Propagated approval for `{}` in PTC", descriptor.name),
            version: 1,
        },
        decision: PermissionDecision {
            session_id,
            turn_id,
            action_id,
            version: 1,
            decision: PermissionDecisionKind::Approved,
        },
    }
}

fn find_valid_approval(
    descriptor: &AgentToolDescriptor,
    options: &PtcEvalOptions,
) -> Result<AgentToolApproval, PtcError> {
    let matching_candidates: Vec<&AgentToolApproval> = options
        .approvals
        .iter()
        .filter(|approval| approval.request.tool == descriptor.name)
        .collect();

    if matching_candidates.is_empty() {
        return Err(PtcError::ApprovalRequired {
            tool: descriptor.name.clone(),
            reason: None,
        });
    }

    let mut last_binding_err = None;
    let mut last_denied = None;
    for candidate in matching_candidates {
        if candidate.decision.decision != PermissionDecisionKind::Approved {
            last_denied = Some(candidate.decision.decision.clone());
            continue;
        }
        match validate_approval_binding(descriptor, candidate, options.session_id.as_deref()) {
            Ok(()) => return Ok(candidate.clone()),
            Err(reason) => last_binding_err = Some(reason),
        }
    }

    if let Some(decision) = last_denied {
        return Err(PtcError::ApprovalDenied {
            tool: descriptor.name.clone(),
            decision,
        });
    }
    if let Some(reason) = last_binding_err {
        return Err(PtcError::InvalidApprovalBinding {
            tool: descriptor.name.clone(),
            reason,
        });
    }

    Err(PtcError::ApprovalRequired {
        tool: descriptor.name.clone(),
        reason: None,
    })
}

fn validate_approval_binding(
    descriptor: &AgentToolDescriptor,
    approval: &AgentToolApproval,
    expected_session_id: Option<&str>,
) -> Result<(), String> {
    let req = &approval.request;
    let dec = &approval.decision;
    if req.session_id.trim().is_empty() || req.action_id.trim().is_empty() {
        return Err("approval request must specify non-empty session_id and action_id".to_owned());
    }
    if req.side_effect != descriptor.side_effect {
        return Err(format!(
            "approval side_effect `{:?}` does not match `{:?}`",
            req.side_effect, descriptor.side_effect
        ));
    }
    if let Some(session_id) = expected_session_id
        && req.session_id != session_id
    {
        return Err("approval session_id does not match execution session_id".to_owned());
    }
    if dec.session_id != req.session_id
        || dec.turn_id != req.turn_id
        || dec.action_id != req.action_id
        || dec.version != req.version
    {
        return Err("approval decision must bind session, turn, action, and version".to_owned());
    }
    Ok(())
}

pub(crate) fn build_child_request(
    descriptor: &AgentToolDescriptor,
    input: Value,
    approval: Option<AgentToolApproval>,
    options: &PtcEvalOptions,
) -> AgentToolExecuteRequest {
    let call_id = approval.as_ref().map(|item| item.request.action_id.clone());
    let session_id = options.session_id.clone().or_else(|| {
        approval
            .as_ref()
            .map(|item| item.request.session_id.clone())
    });
    AgentToolExecuteRequest {
        call_id,
        name: descriptor.name.clone(),
        input,
        session_id,
        approval,
        context: options.context.clone(),
        permission_mode: options.permission_mode,
    }
}

fn resolve_array_source<'a>(
    step_id: &str,
    from_step: &str,
    pointer: Option<&str>,
    step_outputs: &'a BTreeMap<String, Value>,
    call_outputs: &'a BTreeMap<String, Value>,
) -> Result<&'a [Value], PtcError> {
    let base = lookup_step_value(from_step, step_outputs, call_outputs).ok_or_else(|| {
        PtcError::InvalidProgram(format!(
            "step `{step_id}` references unknown step `{from_step}`"
        ))
    })?;
    let target = match pointer.map(str::trim).filter(|ptr| !ptr.is_empty()) {
        Some(ptr) => {
            if !ptr.starts_with('/') {
                return Err(PtcError::InvalidProgram(format!(
                    "step `{step_id}` pointer `{ptr}` must start with `/`"
                )));
            }
            base.pointer(ptr).ok_or_else(|| {
                PtcError::InvalidProgram(format!(
                    "step `{step_id}` pointer `{ptr}` not found in `{from_step}`"
                ))
            })?
        }
        None => base,
    };
    target.as_array().map(Vec::as_slice).ok_or_else(|| {
        PtcError::InvalidProgram(format!(
            "step `{step_id}` target in `{from_step}` must be a JSON array"
        ))
    })
}

fn evaluate_filter(
    items: &[Value],
    field: Option<&str>,
    contains: Option<&str>,
    equals: Option<&Value>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for item in items {
        let inspected = match field.map(str::trim).filter(|f| !f.is_empty()) {
            Some(path) => extract_field_value(item, path),
            None => Some(item.clone()),
        };
        let Some(target) = inspected else {
            continue;
        };
        if let Some(expected) = equals
            && &target != expected
        {
            continue;
        }
        if let Some(needle) = contains
            && !value_contains_text(&target, needle)
        {
            continue;
        }
        if equals.is_none() && contains.is_none() && field.is_some() && target.is_null() {
            continue;
        }
        out.push(item.clone());
    }
    out
}

fn extract_field_value(item: &Value, path: &str) -> Option<Value> {
    if path.starts_with('/') {
        return item.pointer(path).cloned();
    }
    if let Some(obj) = item.as_object()
        && let Some(direct) = obj.get(path)
    {
        return Some(direct.clone());
    }
    resolve_subpath(item, path, path).ok()
}

fn value_contains_text(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|item| value_contains_text(item, needle)),
        Value::Number(num) => num.to_string().contains(needle),
        Value::Bool(flag) => flag.to_string().contains(needle),
        Value::Null | Value::Object(_) => false,
    }
}

fn evaluate_project(
    step_id: &str,
    source: &Value,
    fields: &[String],
    limit: Option<usize>,
) -> Result<Value, PtcError> {
    match source {
        Value::Array(items) => {
            let take = limit.unwrap_or(items.len()).min(items.len());
            let mut projected = Vec::with_capacity(take);
            for item in &items[..take] {
                projected.push(project_single_value(step_id, item, fields)?);
            }
            Ok(Value::Array(projected))
        }
        Value::Object(_) => project_single_value(step_id, source, fields),
        other => {
            if fields.is_empty() {
                Ok(other.clone())
            } else {
                Err(PtcError::InvalidProgram(format!(
                    "project step `{step_id}` cannot extract fields from non-object value"
                )))
            }
        }
    }
}

fn project_single_value(
    step_id: &str,
    value: &Value,
    fields: &[String],
) -> Result<Value, PtcError> {
    if fields.is_empty() {
        return Ok(value.clone());
    }
    let Value::Object(map) = value else {
        return Err(PtcError::InvalidProgram(format!(
            "project step `{step_id}` expected JSON object elements"
        )));
    };
    let mut projected = Map::with_capacity(fields.len());
    for field in fields {
        if let Some(found) = map.get(field) {
            projected.insert(field.clone(), found.clone());
        }
    }
    Ok(Value::Object(projected))
}

pub(crate) fn spill_intermediate_if_needed(
    raw_output: Value,
    config: &PtcPluginConfig,
) -> Result<Value, PtcError> {
    let Some(artifacts_dir) = config.artifacts_dir.as_deref() else {
        return Ok(raw_output);
    };
    let serialized =
        serde_json::to_vec(&raw_output).map_err(|err| PtcError::Serialization(err.to_string()))?;
    if serialized.len() <= config.artifact_spill_bytes {
        return Ok(raw_output);
    }
    let (artifact_path, resource_ref) = write_artifact_spill(artifacts_dir, &serialized)?;
    let preview = truncate_utf8(&String::from_utf8_lossy(&serialized), 512);
    Ok(json!({
        "spilled": true,
        "artifact_path": artifact_path.display().to_string(),
        "resource_ref": resource_ref,
        "total_bytes": serialized.len(),
        "preview": preview,
    }))
}

pub(crate) fn finalize_output(
    raw_output: Value,
    config: &PtcPluginConfig,
    max_output_bytes: usize,
) -> Result<(Value, Option<PathBuf>, Option<ResourceRef>, bool), PtcError> {
    let serialized =
        serde_json::to_vec(&raw_output).map_err(|err| PtcError::Serialization(err.to_string()))?;

    if serialized.len() > config.artifact_spill_bytes
        && let Some(artifacts_dir) = config.artifacts_dir.as_deref()
    {
        let (artifact_path, resource_ref) = write_artifact_spill(artifacts_dir, &serialized)?;
        let serialized_text = String::from_utf8_lossy(&serialized);
        let preview_budget = max_output_bytes.saturating_sub(512).min(1024);
        let preview = truncate_utf8(&serialized_text, preview_budget);
        let mut summary = json!({
            "spilled": true,
            "artifact_path": artifact_path.display().to_string(),
            "resource_ref": resource_ref,
            "total_bytes": serialized.len(),
            "preview": preview,
        });
        if serde_json::to_vec(&summary)
            .map(|bytes| bytes.len() > max_output_bytes)
            .unwrap_or(true)
        {
            summary = json!({
                "spilled": true,
                "artifact_path": artifact_path.display().to_string(),
                "resource_ref": resource_ref,
                "total_bytes": serialized.len(),
            });
        }
        return Ok((summary, Some(artifact_path), Some(resource_ref), true));
    }

    if serialized.len() > max_output_bytes {
        let serialized_text = String::from_utf8_lossy(&serialized);
        let preview_budget = max_output_bytes.saturating_sub(128).min(512);
        let preview = truncate_utf8(&serialized_text, preview_budget);
        let summary = json!({
            "truncated": true,
            "total_bytes": serialized.len(),
            "max_output_bytes": max_output_bytes,
            "preview": preview,
        });
        return Ok((summary, None, None, true));
    }

    Ok((raw_output, None, None, false))
}

fn write_artifact_spill(
    artifacts_dir: &Path,
    bytes: &[u8],
) -> Result<(PathBuf, ResourceRef), PtcError> {
    fs::create_dir_all(artifacts_dir)?;
    let sandbox = WorkspaceSandbox::new(artifacts_dir).map_err(|err| {
        PtcError::Io(std::io::Error::other(format!(
            "invalid PTC artifacts_dir `{}`: {err}",
            artifacts_dir.display()
        )))
    })?;
    let id = Uuid::new_v4();
    let filename = format!("ptc-{id}.json");
    let written = sandbox.write_atomic(&filename, bytes).map_err(|err| {
        PtcError::Io(std::io::Error::other(format!(
            "failed to write PTC artifact `{filename}`: {err}"
        )))
    })?;
    let full_path = sandbox.root().join(&written.path);
    let len = bytes.len() as u64;
    let digest = Sha256::digest(bytes);
    let hash_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let resource_ref = ResourceRef {
        ref_id: RefId::from(format!("ptc.artifact:{id}")),
        resource_id: ResourceId {
            kind_id: "ptc.artifact.json".to_owned(),
            slot_id: filename,
            generation: 1,
            version: 1,
        },
        semantic: ResourceSemantic::FrozenValue,
        provider_id: crate::tools::PLUGIN_ID.to_owned(),
        resource_kind: "ptc.artifact.json".to_owned(),
        schema: "application/json".to_owned(),
        version: 1,
        generation: 1,
        access: ResourceAccess::MmapFile {
            path: full_path.display().to_string(),
            offset: 0,
            len,
            readonly: true,
        },
        size_hint: Some(len),
        content_hash: Some(hash_hex),
        lifetime: ResourceLifetime::Persistent,
        lease: None,
        seal_state: ResourceSealState::Sealed,
    };
    Ok((full_path, resource_ref))
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Reads a bounded UTF-8 slice from a spilled PTC artifact file strictly contained within
/// `artifacts_dir`.
pub fn read_ptc_artifact(
    artifacts_dir: Option<&Path>,
    path: &str,
    offset: usize,
    max_bytes: usize,
) -> Result<Value, PtcError> {
    let base_dir = artifacts_dir.ok_or_else(|| {
        PtcError::InvalidProgram("PTC artifacts directory is not configured".to_owned())
    })?;
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(PtcError::InvalidProgram(
            "artifact `path` must not be empty".to_owned(),
        ));
    }
    let sandbox = WorkspaceSandbox::new(base_dir).map_err(|err| {
        PtcError::Io(std::io::Error::other(format!(
            "invalid PTC artifacts_dir `{}`: {err}",
            base_dir.display()
        )))
    })?;
    let canon_root = fs::canonicalize(sandbox.root())?;
    let requested_path = Path::new(trimmed);
    let canon_target = if requested_path.is_absolute() {
        let canon = fs::canonicalize(requested_path).map_err(|_| {
            PtcError::InvalidProgram(format!(
                "artifact `{trimmed}` does not exist inside artifacts directory"
            ))
        })?;
        if !canon.starts_with(&canon_root) {
            return Err(PtcError::InvalidProgram(format!(
                "artifact path `{trimmed}` escapes artifacts directory"
            )));
        }
        canon
    } else {
        let resolved = sandbox.resolve_existing(trimmed).map_err(|err| {
            PtcError::InvalidProgram(format!("invalid artifact path `{trimmed}`: {err}"))
        })?;
        let canon = fs::canonicalize(&resolved)?;
        if !canon.starts_with(&canon_root) {
            return Err(PtcError::InvalidProgram(format!(
                "artifact path `{trimmed}` escapes artifacts directory"
            )));
        }
        canon
    };
    if !canon_target.is_file() {
        return Err(PtcError::InvalidProgram(format!(
            "artifact `{trimmed}` is not a regular file"
        )));
    }
    let bytes = fs::read(&canon_target)?;
    let total_bytes = bytes.len();
    let start = offset.min(total_bytes);
    let bounded = max_bytes.clamp(1, 256 * 1024);
    let end = start.saturating_add(bounded).min(total_bytes);
    let slice = &bytes[start..end];
    let content = String::from_utf8_lossy(slice).into_owned();
    Ok(serde_json::json!({
        "path": canon_target.display().to_string(),
        "offset": start,
        "next_offset": end,
        "bytes_read": slice.len(),
        "total_bytes": total_bytes,
        "truncated": end < total_bytes,
        "content": content,
    }))
}

const fn default_max_memory_bytes() -> usize {
    DEFAULT_MAX_MEMORY_BYTES
}

const fn default_max_stack_bytes() -> usize {
    DEFAULT_MAX_STACK_BYTES
}

const fn default_script_timeout_ms() -> u64 {
    DEFAULT_SCRIPT_TIMEOUT_MS
}
