use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use mutsuki_agent_services::ToolRegistry;
use rquickjs::{CatchResultExt, Context, Function, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::evaluator::{
    PtcError, PtcEvalOptions, PtcExecutionResult, PtcPluginConfig, PtcToolDispatcher,
    apply_post_hook, apply_pre_hook, authorize_tool, build_child_request, finalize_output,
    read_ptc_artifact, spill_intermediate_if_needed,
};

/// JavaScript/ES2020 PTC program executed inside an embedded QuickJS sandbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtcScriptProgram {
    pub script: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel_calls: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl PtcScriptProgram {
    pub fn new(script: impl Into<String>) -> Self {
        Self {
            script: script.into(),
            max_steps: None,
            max_parallel_calls: None,
            max_output_bytes: None,
            timeout_ms: None,
        }
    }
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

enum BridgeCommand {
    CallSingle {
        tool: String,
        input: Value,
        reply: mpsc::Sender<Result<Value, PtcError>>,
    },
    CallParallel {
        calls: Vec<(String, Value)>,
        reply: mpsc::Sender<Result<Vec<Value>, PtcError>>,
    },
    CallParallelSettled {
        calls: Vec<(String, Value)>,
        reply: mpsc::Sender<Vec<Result<Value, PtcError>>>,
    },
    Finished(Result<ScriptWorkerResult, PtcError>),
}

struct ScriptWorkerResult {
    value: Value,
    logs: Vec<String>,
}

const JS_SANDBOX_PRELUDE: &str = r#"
const __ptc_logs = [];
const __ptc_format_args = (args) => args.map((a) => {
  if (typeof a === "string") return a;
  try { return JSON.stringify(a); } catch (_) { return String(a); }
}).join(" ");
const __ptc_push_log = (prefix, args) => {
  if (__ptc_logs.length < 64) {
    const line = __ptc_format_args(args);
    __ptc_logs.push(prefix ? `${prefix}${line}` : line);
  }
};
globalThis.console = {
  log: (...args) => __ptc_push_log("", args),
  info: (...args) => __ptc_push_log("", args),
  warn: (...args) => __ptc_push_log("[warn] ", args),
  error: (...args) => __ptc_push_log("[error] ", args),
};

const __ptc_build_error = (envelope, fallbackMsg) => {
  const err = new Error(envelope.message || fallbackMsg);
  err.code = envelope.code || "ptc.tool_error";
  err.approval_required = Boolean(envelope.approval_required);
  if (envelope.tool) err.tool = envelope.tool;
  if (envelope.reason) err.reason = envelope.reason;
  return err;
};

const __ptc_invoke_single = (toolName, args) => {
  const payload = (args === undefined || args === null) ? {} : args;
  const raw = __ptc_host_call(String(toolName), JSON.stringify(payload));
  const envelope = JSON.parse(raw);
  if (!envelope.ok) {
    throw __ptc_build_error(envelope, "PTC tool call failed");
  }
  return envelope.value;
};

const __ptc_invoke_parallel = (calls) => {
  if (!Array.isArray(calls)) {
    throw new Error("tools.parallel expects an array of { tool, input } calls");
  }
  const normalized = calls.map((entry) => {
    if (Array.isArray(entry)) {
      return { tool: String(entry[0]), input: entry[1] ?? {} };
    }
    return { tool: String(entry.tool), input: entry.input ?? {} };
  });
  const raw = __ptc_host_parallel(JSON.stringify(normalized));
  const envelope = JSON.parse(raw);
  if (!envelope.ok) {
    throw __ptc_build_error(envelope, "PTC parallel call failed");
  }
  return envelope.value;
};

let __ptc_async_queue = [];
let __ptc_async_scheduled = false;

const __ptc_flush_async = () => {
  __ptc_async_scheduled = false;
  const batch = __ptc_async_queue;
  __ptc_async_queue = [];
  if (batch.length === 0) return;
  try {
    const calls = batch.map((b) => ({ tool: b.tool, input: b.input }));
    const raw = __ptc_host_parallel_settled(JSON.stringify(calls));
    const envelope = JSON.parse(raw);
    if (!envelope.ok || !Array.isArray(envelope.results)) {
      const topErr = __ptc_build_error(envelope, "PTC async batch failed");
      for (let i = 0; i < batch.length; i++) {
        batch[i].reject(topErr);
      }
      return;
    }
    for (let i = 0; i < batch.length; i++) {
      const item = envelope.results[i];
      if (item && item.ok) {
        batch[i].resolve(item.value);
      } else {
        batch[i].reject(__ptc_build_error(item || {}, "PTC async call failed"));
      }
    }
  } catch (err) {
    for (let i = 0; i < batch.length; i++) {
      batch[i].reject(err);
    }
  }
};

const __ptc_invoke_async = (toolName, args) => {
  const payload = (args === undefined || args === null) ? {} : args;
  return new Promise((resolve, reject) => {
    __ptc_async_queue.push({ tool: String(toolName), input: payload, resolve, reject });
    if (!__ptc_async_scheduled) {
      __ptc_async_scheduled = true;
      Promise.resolve().then(__ptc_flush_async);
    }
  });
};

const __ptc_read_artifact = (path, opts) => {
  const options = (opts && typeof opts === "object") ? opts : {};
  const offset = typeof options.offset === "number" ? Math.max(0, Math.floor(options.offset)) : 0;
  const maxBytes = typeof options.max_bytes === "number" ? Math.max(1, Math.floor(options.max_bytes)) : 32768;
  const raw = __ptc_host_read_artifact(String(path ?? ""), offset, maxBytes);
  const envelope = JSON.parse(raw);
  if (!envelope.ok) {
    throw __ptc_build_error(envelope, "PTC readArtifact failed");
  }
  return envelope.value;
};
globalThis.readArtifact = __ptc_read_artifact;

const __makeProxy = (prefix, asyncMode) => {
  const target = function(args) {
    if (!prefix) {
      throw new Error("Specify a tool name, e.g. tools.workspace.read_file({...}) or tools.call(name, args)");
    }
    return asyncMode ? __ptc_invoke_async(prefix, args) : __ptc_invoke_single(prefix, args);
  };
  return new Proxy(target, {
    get(_t, prop) {
      if (typeof prop !== "string") return undefined;
      if (!prefix && !asyncMode) {
        if (prop === "call") return __ptc_invoke_single;
        if (prop === "parallel") return __ptc_invoke_parallel;
        if (prop === "callAsync") return __ptc_invoke_async;
        if (prop === "readArtifact") return __ptc_read_artifact;
        if (prop === "async") return __makeProxy("", true);
      }
      if (prop === "then") return undefined;
      const next = prefix ? `${prefix}.${prop}` : prop;
      return __makeProxy(next, asyncMode);
    },
  });
};

globalThis.tools = __makeProxy("", false);
"#;

/// Executes an ES2020 JavaScript script inside an embedded QuickJS sandbox with memory, stack,
/// timeout, step-count, permission/approval, hook, and `ResourceRef` spill enforcement.
pub async fn evaluate_script(
    program: &PtcScriptProgram,
    registry: &ToolRegistry,
    dispatcher: &dyn PtcToolDispatcher,
    config: &PtcPluginConfig,
    options: &PtcEvalOptions,
) -> Result<PtcExecutionResult, PtcError> {
    let started = Instant::now();
    if program.script.trim().is_empty() {
        return Err(PtcError::InvalidProgram(
            "PTC script must not be empty".to_owned(),
        ));
    }

    let max_steps = program
        .max_steps
        .map_or(config.max_steps, |limit| limit.min(config.max_steps));
    if max_steps == 0 {
        return Err(PtcError::InvalidProgram(
            "max_steps must be greater than zero".to_owned(),
        ));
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

    let timeout_ms = program
        .timeout_ms
        .map_or(config.script_timeout_ms, |limit| {
            limit.min(config.script_timeout_ms)
        })
        .max(1);
    let deadline = started + Duration::from_millis(timeout_ms);
    let max_memory_bytes = config.max_memory_bytes;
    let max_stack_bytes = config.max_stack_bytes;
    let script_source = program.script.clone();
    let active_hook = options.hook.as_deref().or(config.hook.as_deref());

    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<BridgeCommand>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel_guard = CancelOnDrop(Arc::clone(&cancelled));
    let worker_cancelled = Arc::clone(&cancelled);

    let artifacts_dir_worker = config.artifacts_dir.clone();
    let worker = std::thread::spawn(move || {
        let outcome = run_quickjs_worker(
            QuickJsWorkerConfig {
                script_source: &script_source,
                max_memory_bytes,
                max_stack_bytes,
                timeout_ms,
                deadline,
                cancelled: worker_cancelled,
                artifacts_dir: artifacts_dir_worker,
            },
            cmd_tx.clone(),
        );
        let _ = cmd_tx.send(BridgeCommand::Finished(outcome));
    });

    let mut tool_calls_executed = 0usize;
    let mut parallel_batches = 0usize;
    let mut first_fatal_error: Option<PtcError> = None;
    let in_tokio_runtime = tokio::runtime::Handle::try_current().is_ok();

    let script_result: Result<ScriptWorkerResult, PtcError> = loop {
        let now = Instant::now();
        if now >= deadline {
            cancelled.store(true, Ordering::Release);
            break Err(PtcError::ExecutionTimeout { timeout_ms });
        }
        let remaining = deadline.saturating_duration_since(now);
        let next_cmd = if in_tokio_runtime {
            match tokio::time::timeout(remaining, cmd_rx.recv()).await {
                Ok(Some(cmd)) => Ok(cmd),
                Ok(None) => Err(mpsc::RecvTimeoutError::Disconnected),
                Err(_) => Err(mpsc::RecvTimeoutError::Timeout),
            }
        } else {
            recv_command_non_tokio(&mut cmd_rx, deadline)
        };
        match next_cmd {
            Ok(BridgeCommand::CallSingle { tool, input, reply }) => {
                if tool_calls_executed + 1 > max_steps {
                    let err = PtcError::StepLimitExceeded {
                        steps: tool_calls_executed + 1,
                        max_steps,
                    };
                    if first_fatal_error.is_none() {
                        first_fatal_error = Some(PtcError::StepLimitExceeded {
                            steps: tool_calls_executed + 1,
                            max_steps,
                        });
                    }
                    let _ = reply.send(Err(err));
                    continue;
                }
                let remaining_call = deadline.saturating_duration_since(Instant::now());
                let call_fut = execute_validated_single(
                    &tool,
                    input,
                    registry,
                    dispatcher,
                    config,
                    options,
                    active_hook,
                );
                let call_res = if tokio::runtime::Handle::try_current().is_ok() {
                    match tokio::time::timeout(remaining_call, call_fut).await {
                        Ok(res) => res,
                        Err(_) => {
                            cancelled.store(true, Ordering::Release);
                            let err = PtcError::ExecutionTimeout { timeout_ms };
                            let _ = reply.send(Err(clone_ptc_error(&err)));
                            break Err(err);
                        }
                    }
                } else {
                    call_fut.await
                };
                match call_res {
                    Ok(val) => {
                        tool_calls_executed += 1;
                        let _ = reply.send(Ok(val));
                    }
                    Err(err) => {
                        if first_fatal_error.is_none() {
                            first_fatal_error = Some(clone_ptc_error(&err));
                        }
                        let _ = reply.send(Err(err));
                    }
                }
            }
            Ok(BridgeCommand::CallParallel { calls, reply }) => {
                if calls.is_empty() {
                    let _ = reply.send(Ok(Vec::new()));
                    continue;
                }
                if calls.len() > max_parallel_calls {
                    let err = PtcError::ParallelLimitExceeded {
                        calls: calls.len(),
                        max_parallel_calls,
                    };
                    if first_fatal_error.is_none() {
                        first_fatal_error = Some(PtcError::ParallelLimitExceeded {
                            calls: calls.len(),
                            max_parallel_calls,
                        });
                    }
                    let _ = reply.send(Err(err));
                    continue;
                }
                if tool_calls_executed + calls.len() > max_steps {
                    let err = PtcError::StepLimitExceeded {
                        steps: tool_calls_executed + calls.len(),
                        max_steps,
                    };
                    if first_fatal_error.is_none() {
                        first_fatal_error = Some(PtcError::StepLimitExceeded {
                            steps: tool_calls_executed + calls.len(),
                            max_steps,
                        });
                    }
                    let _ = reply.send(Err(err));
                    continue;
                }
                let remaining_batch = deadline.saturating_duration_since(Instant::now());
                let batch_fut = execute_validated_parallel(
                    calls,
                    registry,
                    dispatcher,
                    config,
                    options,
                    active_hook,
                );
                let batch_res = if tokio::runtime::Handle::try_current().is_ok() {
                    match tokio::time::timeout(remaining_batch, batch_fut).await {
                        Ok(res) => res,
                        Err(_) => {
                            cancelled.store(true, Ordering::Release);
                            let err = PtcError::ExecutionTimeout { timeout_ms };
                            let _ = reply.send(Err(clone_ptc_error(&err)));
                            break Err(err);
                        }
                    }
                } else {
                    batch_fut.await
                };
                match batch_res {
                    Ok(vals) => {
                        tool_calls_executed += vals.len();
                        parallel_batches += 1;
                        let _ = reply.send(Ok(vals));
                    }
                    Err(err) => {
                        if first_fatal_error.is_none() {
                            first_fatal_error = Some(clone_ptc_error(&err));
                        }
                        let _ = reply.send(Err(err));
                    }
                }
            }
            Ok(BridgeCommand::CallParallelSettled { calls, reply }) => {
                if calls.len() > max_parallel_calls {
                    let err = PtcError::ParallelLimitExceeded {
                        calls: calls.len(),
                        max_parallel_calls,
                    };
                    if first_fatal_error.is_none() {
                        first_fatal_error = Some(PtcError::ParallelLimitExceeded {
                            calls: calls.len(),
                            max_parallel_calls,
                        });
                    }
                    let count = calls.len();
                    let _ = reply.send((0..count).map(|_| Err(clone_ptc_error(&err))).collect());
                    continue;
                }
                if tool_calls_executed + calls.len() > max_steps {
                    let err = PtcError::StepLimitExceeded {
                        steps: tool_calls_executed + calls.len(),
                        max_steps,
                    };
                    if first_fatal_error.is_none() {
                        first_fatal_error = Some(PtcError::StepLimitExceeded {
                            steps: tool_calls_executed + calls.len(),
                            max_steps,
                        });
                    }
                    let count = calls.len();
                    let _ = reply.send((0..count).map(|_| Err(clone_ptc_error(&err))).collect());
                    continue;
                }
                let remaining_batch = deadline.saturating_duration_since(Instant::now());
                let settled_fut = execute_validated_parallel_settled(
                    calls,
                    registry,
                    dispatcher,
                    config,
                    options,
                    active_hook,
                );
                let settled_res = if tokio::runtime::Handle::try_current().is_ok() {
                    match tokio::time::timeout(remaining_batch, settled_fut).await {
                        Ok(res) => res,
                        Err(_) => {
                            cancelled.store(true, Ordering::Release);
                            let err = PtcError::ExecutionTimeout { timeout_ms };
                            let _ = reply.send(vec![Err(clone_ptc_error(&err))]);
                            break Err(err);
                        }
                    }
                } else {
                    settled_fut.await
                };
                for item in &settled_res {
                    match item {
                        Ok(_) => tool_calls_executed += 1,
                        Err(err) => {
                            if first_fatal_error.is_none() {
                                first_fatal_error = Some(clone_ptc_error(err));
                            }
                        }
                    }
                }
                parallel_batches += 1;
                let _ = reply.send(settled_res);
            }
            Ok(BridgeCommand::Finished(res)) => {
                break match res {
                    Ok(val) => Ok(val),
                    Err(script_err) => {
                        // Preserve structured host policy error (e.g. ApprovalRequired / RecursionForbidden / HookDenied)
                        // when JS propagated it uncaught out of the script.
                        if let Some(host_err) = first_fatal_error.take()
                            && matches!(script_err, PtcError::ScriptError(_))
                        {
                            Err(host_err)
                        } else {
                            Err(script_err)
                        }
                    }
                };
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cancelled.store(true, Ordering::Release);
                break Err(PtcError::ExecutionTimeout { timeout_ms });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err(PtcError::ScriptError(
                    "QuickJS worker thread terminated unexpectedly".to_owned(),
                ));
            }
        }
    };

    cancelled.store(true, Ordering::Release);
    if in_tokio_runtime {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = worker.join();
        })
        .await;
    } else {
        let _ = worker.join();
    }

    let worker_output = script_result?;
    let (final_output, artifact_path, artifact_ref, truncated) =
        finalize_output(worker_output.value, config, max_output_bytes)?;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(PtcExecutionResult {
        steps_executed: tool_calls_executed.max(1),
        tool_calls_executed,
        parallel_batches,
        final_output,
        logs: worker_output.logs,
        artifact_path,
        artifact_ref,
        truncated,
        duration_ms,
    })
}

async fn execute_validated_single(
    tool: &str,
    input: Value,
    registry: &ToolRegistry,
    dispatcher: &dyn PtcToolDispatcher,
    config: &PtcPluginConfig,
    options: &PtcEvalOptions,
    hook: Option<&dyn crate::evaluator::PtcToolHook>,
) -> Result<Value, PtcError> {
    let (descriptor, approval) = authorize_tool(tool, registry, options)?;
    let input = apply_pre_hook(hook, &descriptor, input, approval.is_some(), options)?;
    let request = build_child_request(&descriptor, input.clone(), approval, options);
    let output = dispatcher
        .call_tool(&descriptor, request)
        .await
        .map_err(|err| PtcError::ToolExecutionFailed {
            tool: descriptor.name.clone(),
            code: err.code,
            message: err.message,
        })?;
    apply_post_hook(hook, &descriptor.name, &input, &output, options)?;
    spill_intermediate_if_needed(output, config)
}

async fn execute_validated_parallel(
    calls: Vec<(String, Value)>,
    registry: &ToolRegistry,
    dispatcher: &dyn PtcToolDispatcher,
    config: &PtcPluginConfig,
    options: &PtcEvalOptions,
    hook: Option<&dyn crate::evaluator::PtcToolHook>,
) -> Result<Vec<Value>, PtcError> {
    let mut prepared = Vec::with_capacity(calls.len());
    for (tool, input) in calls {
        let (descriptor, approval) = authorize_tool(&tool, registry, options)?;
        let input = apply_pre_hook(hook, &descriptor, input, approval.is_some(), options)?;
        let request = build_child_request(&descriptor, input, approval, options);
        prepared.push((descriptor, request));
    }
    let meta: Vec<(String, Value)> = prepared
        .iter()
        .map(|(d, r)| (d.name.clone(), r.input.clone()))
        .collect();
    let results =
        dispatcher
            .call_batch(prepared)
            .await
            .map_err(|err| PtcError::ToolExecutionFailed {
                tool: "parallel".to_owned(),
                code: err.code,
                message: err.message,
            })?;
    let mut out = Vec::with_capacity(results.len());
    for ((tool_name, inp), res) in meta.into_iter().zip(results) {
        apply_post_hook(hook, &tool_name, &inp, &res, options)?;
        out.push(spill_intermediate_if_needed(res, config)?);
    }
    Ok(out)
}

async fn execute_validated_parallel_settled(
    calls: Vec<(String, Value)>,
    registry: &ToolRegistry,
    dispatcher: &dyn PtcToolDispatcher,
    config: &PtcPluginConfig,
    options: &PtcEvalOptions,
    hook: Option<&dyn crate::evaluator::PtcToolHook>,
) -> Vec<Result<Value, PtcError>> {
    let mut final_slots: Vec<Option<Result<Value, PtcError>>> = (0..calls.len()).map(|_| None).collect();
    let mut dispatch_indices = Vec::new();
    let mut prepared = Vec::new();
    let mut meta = Vec::new();

    for (idx, (tool, input)) in calls.into_iter().enumerate() {
        match authorize_tool(&tool, registry, options) {
            Ok((descriptor, approval)) => {
                match apply_pre_hook(hook, &descriptor, input, approval.is_some(), options) {
                    Ok(resolved_input) => {
                        let request =
                            build_child_request(&descriptor, resolved_input.clone(), approval, options);
                        dispatch_indices.push(idx);
                        meta.push((descriptor.name.clone(), resolved_input));
                        prepared.push((descriptor, request));
                    }
                    Err(err) => {
                        final_slots[idx] = Some(Err(err));
                    }
                }
            }
            Err(err) => {
                final_slots[idx] = Some(Err(err));
            }
        }
    }

    if !prepared.is_empty() {
        let settled = dispatcher.call_batch_settled(prepared).await;
        for ((idx, (tool_name, inp)), outcome) in
            dispatch_indices.into_iter().zip(meta).zip(settled)
        {
            let resolved = match outcome {
                Ok(val) => {
                    if let Err(err) = apply_post_hook(hook, &tool_name, &inp, &val, options) {
                        Err(err)
                    } else {
                        spill_intermediate_if_needed(val, config)
                    }
                }
                Err(err) => Err(PtcError::ToolExecutionFailed {
                    tool: tool_name,
                    code: err.code,
                    message: err.message,
                }),
            };
            final_slots[idx] = Some(resolved);
        }
    }

    final_slots
        .into_iter()
        .map(|slot| {
            slot.unwrap_or_else(|| Err(PtcError::ScriptError("missing settled slot".to_owned())))
        })
        .collect()
}

fn recv_command_non_tokio(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>,
    deadline: Instant,
) -> Result<BridgeCommand, mpsc::RecvTimeoutError> {
    loop {
        match rx.try_recv() {
            Ok(cmd) => return Ok(cmd),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(mpsc::RecvTimeoutError::Timeout);
                }
                std::thread::sleep(
                    deadline
                        .saturating_duration_since(now)
                        .min(Duration::from_millis(2)),
                );
            }
        }
    }
}

struct QuickJsWorkerConfig<'a> {
    script_source: &'a str,
    max_memory_bytes: usize,
    max_stack_bytes: usize,
    timeout_ms: u64,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    artifacts_dir: Option<PathBuf>,
}

fn run_quickjs_worker(
    cfg: QuickJsWorkerConfig<'_>,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<BridgeCommand>,
) -> Result<ScriptWorkerResult, PtcError> {
    let QuickJsWorkerConfig {
        script_source,
        max_memory_bytes,
        max_stack_bytes,
        timeout_ms,
        deadline,
        cancelled,
        artifacts_dir,
    } = cfg;
    let rt = Runtime::new()
        .map_err(|err| PtcError::ScriptError(format!("failed to create QuickJS runtime: {err}")))?;
    rt.set_memory_limit(max_memory_bytes);
    rt.set_max_stack_size(max_stack_bytes);

    let timed_out = Arc::new(AtomicBool::new(false));
    let timed_out_flag = Arc::clone(&timed_out);
    let cancel_flag = Arc::clone(&cancelled);
    rt.set_interrupt_handler(Some(Box::new(move || {
        if cancel_flag.load(Ordering::Acquire) || Instant::now() >= deadline {
            timed_out_flag.store(true, Ordering::Release);
            true
        } else {
            false
        }
    })));

    let ctx = Context::full(&rt)
        .map_err(|err| PtcError::ScriptError(format!("failed to create QuickJS context: {err}")))?;

    let eval_outcome: Result<(), PtcError> = ctx.with(|ctx| {
        let globals = ctx.globals();

        let single_tx = cmd_tx.clone();
        let host_call = Function::new(ctx.clone(), move |tool: String, args_json: String| {
            let input: Value = serde_json::from_str(&args_json).unwrap_or_else(|_| json!({}));
            let (reply_tx, reply_rx) = mpsc::channel();
            if single_tx
                .send(BridgeCommand::CallSingle {
                    tool,
                    input,
                    reply: reply_tx,
                })
                .is_err()
            {
                return json!({
                    "ok": false,
                    "code": "ptc.bridge_closed",
                    "message": "PTC host bridge closed"
                })
                .to_string();
            }
            match reply_rx.recv() {
                Ok(Ok(val)) => json!({ "ok": true, "value": val }).to_string(),
                Ok(Err(err)) => encode_host_error_envelope(&err),
                Err(_) => json!({
                    "ok": false,
                    "code": "ptc.bridge_closed",
                    "message": "PTC host bridge disconnected"
                })
                .to_string(),
            }
        })
        .map_err(|err| PtcError::ScriptError(format!("failed binding __ptc_host_call: {err}")))?;
        globals.set("__ptc_host_call", host_call).map_err(|err| {
            PtcError::ScriptError(format!("failed setting __ptc_host_call: {err}"))
        })?;

        let parallel_tx = cmd_tx.clone();
        let host_parallel = Function::new(ctx.clone(), move |calls_json: String| {
            let raw_calls: Value = match serde_json::from_str(&calls_json) {
                Ok(v) => v,
                Err(err) => {
                    return json!({
                        "ok": false,
                        "code": "ptc.invalid_program",
                        "message": format!("invalid parallel calls payload: {err}")
                    })
                    .to_string();
                }
            };
            let Some(arr) = raw_calls.as_array() else {
                return json!({
                    "ok": false,
                    "code": "ptc.invalid_program",
                    "message": "parallel calls must be an array"
                })
                .to_string();
            };
            let mut parsed = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(tool) = item.get("tool").and_then(Value::as_str) else {
                    return json!({
                        "ok": false,
                        "code": "ptc.invalid_program",
                        "message": "each parallel call requires a string `tool`"
                    })
                    .to_string();
                };
                let input = item.get("input").cloned().unwrap_or_else(|| json!({}));
                parsed.push((tool.to_owned(), input));
            }
            let (reply_tx, reply_rx) = mpsc::channel();
            if parallel_tx
                .send(BridgeCommand::CallParallel {
                    calls: parsed,
                    reply: reply_tx,
                })
                .is_err()
            {
                return json!({
                    "ok": false,
                    "code": "ptc.bridge_closed",
                    "message": "PTC host bridge closed"
                })
                .to_string();
            }
            match reply_rx.recv() {
                Ok(Ok(vals)) => json!({ "ok": true, "value": vals }).to_string(),
                Ok(Err(err)) => encode_host_error_envelope(&err),
                Err(_) => json!({
                    "ok": false,
                    "code": "ptc.bridge_closed",
                    "message": "PTC host bridge disconnected"
                })
                .to_string(),
            }
        })
        .map_err(|err| {
            PtcError::ScriptError(format!("failed binding __ptc_host_parallel: {err}"))
        })?;
        globals
            .set("__ptc_host_parallel", host_parallel)
            .map_err(|err| {
                PtcError::ScriptError(format!("failed setting __ptc_host_parallel: {err}"))
            })?;

        let parallel_settled_tx = cmd_tx.clone();
        let host_parallel_settled = Function::new(ctx.clone(), move |calls_json: String| {
            let raw_calls: Value = match serde_json::from_str(&calls_json) {
                Ok(v) => v,
                Err(err) => {
                    return json!({
                        "ok": false,
                        "code": "ptc.invalid_program",
                        "message": format!("invalid parallel calls payload: {err}")
                    })
                    .to_string();
                }
            };
            let Some(arr) = raw_calls.as_array() else {
                return json!({
                    "ok": false,
                    "code": "ptc.invalid_program",
                    "message": "parallel calls must be an array"
                })
                .to_string();
            };
            let mut parsed = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(tool) = item.get("tool").and_then(Value::as_str) else {
                    return json!({
                        "ok": false,
                        "code": "ptc.invalid_program",
                        "message": "each parallel call requires a string `tool`"
                    })
                    .to_string();
                };
                let input = item.get("input").cloned().unwrap_or_else(|| json!({}));
                parsed.push((tool.to_owned(), input));
            }
            let (reply_tx, reply_rx) = mpsc::channel();
            if parallel_settled_tx
                .send(BridgeCommand::CallParallelSettled {
                    calls: parsed,
                    reply: reply_tx,
                })
                .is_err()
            {
                return json!({
                    "ok": false,
                    "code": "ptc.bridge_closed",
                    "message": "PTC host bridge closed"
                })
                .to_string();
            }
            match reply_rx.recv() {
                Ok(outcomes) => {
                    let results: Vec<Value> = outcomes
                        .into_iter()
                        .map(|res| match res {
                            Ok(val) => json!({ "ok": true, "value": val }),
                            Err(err) => serde_json::from_str::<Value>(&encode_host_error_envelope(&err))
                                .unwrap_or_else(|_| json!({ "ok": false, "message": err.to_string() })),
                        })
                        .collect();
                    json!({ "ok": true, "results": results }).to_string()
                }
                Err(_) => json!({
                    "ok": false,
                    "code": "ptc.bridge_closed",
                    "message": "PTC host bridge disconnected"
                })
                .to_string(),
            }
        })
        .map_err(|err| {
            PtcError::ScriptError(format!("failed binding __ptc_host_parallel_settled: {err}"))
        })?;
        globals
            .set("__ptc_host_parallel_settled", host_parallel_settled)
            .map_err(|err| {
                PtcError::ScriptError(format!(
                    "failed setting __ptc_host_parallel_settled: {err}"
                ))
            })?;

        let read_artifact_fn =
            Function::new(ctx.clone(), move |path: String, offset: usize, max_bytes: usize| {
                match read_ptc_artifact(artifacts_dir.as_deref(), &path, offset, max_bytes) {
                    Ok(value) => json!({ "ok": true, "value": value }).to_string(),
                    Err(err) => encode_host_error_envelope(&err),
                }
            })
            .map_err(|err| {
                PtcError::ScriptError(format!("failed binding __ptc_host_read_artifact: {err}"))
            })?;
        globals
            .set("__ptc_host_read_artifact", read_artifact_fn)
            .map_err(|err| {
                PtcError::ScriptError(format!("failed setting __ptc_host_read_artifact: {err}"))
            })?;

        ctx.eval::<(), _>(JS_SANDBOX_PRELUDE)
            .catch(&ctx)
            .map_err(|err| classify_quickjs_error(err, &timed_out, timeout_ms, max_memory_bytes))?;

        let wrapped = format!(
            r#"
globalThis.__ptc_done = false;
globalThis.__ptc_ok = false;
globalThis.__ptc_result_json = "null";
globalThis.__ptc_error = null;

(async () => {{
{script_source}
}})().then(
  (value) => {{
    globalThis.__ptc_ok = true;
    globalThis.__ptc_result_json = JSON.stringify(value === undefined ? null : value);
    globalThis.__ptc_done = true;
  }},
  (err) => {{
    globalThis.__ptc_ok = false;
    const msg = (err && err.message) ? String(err.message) : String(err);
    const stack = (err && err.stack) ? String(err.stack).trim() : "";
    globalThis.__ptc_error = stack && !stack.includes(msg) ? (msg + "\n" + stack) : (stack || msg);
    globalThis.__ptc_done = true;
  }}
);
"#
        );

        ctx.eval::<(), _>(wrapped.as_str())
            .catch(&ctx)
            .map_err(|err| classify_quickjs_error(err, &timed_out, timeout_ms, max_memory_bytes))?;
        if let Err(err) = ctx.drain_jobs() {
            return Err(classify_error_message(
                err.to_string(),
                &timed_out,
                timeout_ms,
                max_memory_bytes,
            ));
        }
        Ok(())
    });
    eval_outcome?;

    let (result, logs_json): (Result<String, PtcError>, String) = ctx.with(|ctx| {
        let logs_json: String = ctx
            .eval::<String, _>("JSON.stringify(__ptc_logs)")
            .unwrap_or_else(|_| "[]".to_owned());
        if timed_out.load(Ordering::Acquire) {
            return (Err(PtcError::ExecutionTimeout { timeout_ms }), logs_json);
        }
        let globals = ctx.globals();
        let done: bool = globals.get("__ptc_done").unwrap_or(false);
        if !done {
            return (
                Err(PtcError::ScriptError(
                    "PTC script promise did not settle (unresolved pending promise)".to_owned(),
                )),
                logs_json,
            );
        }
        let ok: bool = globals.get("__ptc_ok").unwrap_or(false);
        if !ok {
            let err_msg: String = globals
                .get::<_, Option<String>>("__ptc_error")
                .ok()
                .flatten()
                .unwrap_or_else(|| "unknown QuickJS exception".to_owned());
            return (
                Err(classify_error_message(
                    err_msg,
                    &timed_out,
                    timeout_ms,
                    max_memory_bytes,
                )),
                logs_json,
            );
        }

        let json_str: String = globals
            .get("__ptc_result_json")
            .unwrap_or_else(|_| "null".to_owned());
        (Ok(json_str), logs_json)
    });

    let logs: Vec<String> = serde_json::from_str(&logs_json).unwrap_or_default();
    let json_str = match result {
        Ok(s) => s,
        Err(PtcError::ScriptError(msg)) if !logs.is_empty() => {
            return Err(PtcError::ScriptError(format!(
                "{msg}\n[console]\n{}",
                logs.join("\n")
            )));
        }
        Err(err) => return Err(err),
    };

    let value: Value = serde_json::from_str(&json_str).map_err(|err| {
        PtcError::Serialization(format!("failed decoding QuickJS JSON result: {err}"))
    })?;
    Ok(ScriptWorkerResult { value, logs })
}

fn encode_host_error_envelope(err: &PtcError) -> String {
    let (approval_required, tool, reason) = match err {
        PtcError::ApprovalRequired { tool } => (
            true,
            Some(tool.as_str()),
            Some("explicit_approval_required"),
        ),
        PtcError::ApprovalDenied { tool, .. } => {
            (false, Some(tool.as_str()), Some("approval_denied"))
        }
        PtcError::InvalidApprovalBinding { tool, reason } => {
            (false, Some(tool.as_str()), Some(reason.as_str()))
        }
        PtcError::ReadOnlyBlocked { tool } => {
            (false, Some(tool.as_str()), Some("read_only_blocked"))
        }
        _ => (false, None, None),
    };
    json!({
        "ok": false,
        "code": err.code(),
        "message": err.to_string(),
        "approval_required": approval_required,
        "tool": tool,
        "reason": reason,
    })
    .to_string()
}

fn classify_quickjs_error(
    err: rquickjs::CaughtError<'_>,
    timed_out: &AtomicBool,
    timeout_ms: u64,
    max_memory_bytes: usize,
) -> PtcError {
    let msg = err.to_string();
    classify_error_message(msg, timed_out, timeout_ms, max_memory_bytes)
}

fn classify_error_message(
    msg: String,
    timed_out: &AtomicBool,
    timeout_ms: u64,
    max_memory_bytes: usize,
) -> PtcError {
    let lower = msg.to_ascii_lowercase();
    if timed_out.load(Ordering::Acquire) || lower.contains("interrupted") {
        return PtcError::ExecutionTimeout { timeout_ms };
    }
    if lower.contains("out of memory") || lower.contains("memory limit") {
        return PtcError::MemoryLimitExceeded {
            limit_bytes: max_memory_bytes,
        };
    }
    PtcError::ScriptError(msg)
}

fn clone_ptc_error(err: &PtcError) -> PtcError {
    match err {
        PtcError::InvalidProgram(m) => PtcError::InvalidProgram(m.clone()),
        PtcError::ScriptError(m) => PtcError::ScriptError(m.clone()),
        PtcError::ExecutionTimeout { timeout_ms } => PtcError::ExecutionTimeout {
            timeout_ms: *timeout_ms,
        },
        PtcError::MemoryLimitExceeded { limit_bytes } => PtcError::MemoryLimitExceeded {
            limit_bytes: *limit_bytes,
        },
        PtcError::StepLimitExceeded { steps, max_steps } => PtcError::StepLimitExceeded {
            steps: *steps,
            max_steps: *max_steps,
        },
        PtcError::ParallelLimitExceeded {
            calls,
            max_parallel_calls,
        } => PtcError::ParallelLimitExceeded {
            calls: *calls,
            max_parallel_calls: *max_parallel_calls,
        },
        PtcError::RecursionForbidden { tool } => {
            PtcError::RecursionForbidden { tool: tool.clone() }
        }
        PtcError::UnknownTool { tool } => PtcError::UnknownTool { tool: tool.clone() },
        PtcError::ToolNotAllowed { tool } => PtcError::ToolNotAllowed { tool: tool.clone() },
        PtcError::NonRoutedTool { tool } => PtcError::NonRoutedTool { tool: tool.clone() },
        PtcError::ReadOnlyBlocked { tool } => PtcError::ReadOnlyBlocked { tool: tool.clone() },
        PtcError::ApprovalRequired { tool } => PtcError::ApprovalRequired { tool: tool.clone() },
        PtcError::ApprovalDenied { tool, decision } => PtcError::ApprovalDenied {
            tool: tool.clone(),
            decision: decision.clone(),
        },
        PtcError::InvalidApprovalBinding { tool, reason } => PtcError::InvalidApprovalBinding {
            tool: tool.clone(),
            reason: reason.clone(),
        },
        PtcError::HookDenied { tool, reason } => PtcError::HookDenied {
            tool: tool.clone(),
            reason: reason.clone(),
        },
        PtcError::TemplateError(m) => PtcError::TemplateError(m.clone()),
        PtcError::ToolExecutionFailed {
            tool,
            code,
            message,
        } => PtcError::ToolExecutionFailed {
            tool: tool.clone(),
            code: code.clone(),
            message: message.clone(),
        },
        PtcError::Serialization(m) => PtcError::Serialization(m.clone()),
        PtcError::Io(e) => PtcError::Io(std::io::Error::new(e.kind(), e.to_string())),
    }
}
