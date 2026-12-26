//! 让不同会话的工具同时运行，见 `docs/design/v2-harness-architecture.md`。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use mutsuki_agent_contracts::AGENT_RUN_PROTOCOL;
use mutsuki_runtime_contracts::{
    AsyncInvocation, AsyncInvocationHandle, CancelPolicy, CompletionBatch, InvocationMode,
    PluginManifest, RunnerConcurrency, RunnerContext, RunnerDescriptor, RuntimeError, TaskHandle,
    TaskId, WorkBatch,
};
use mutsuki_runtime_core::{
    AsyncBatchHandler, AsyncCompletionFuture, Runner, RuntimeFailure, RuntimeResult,
};
use mutsuki_runtime_host::{
    AsyncEventSink, AsyncExecutor, AsyncExecutorEvent, AsyncExecutorSnapshot, HostRuntimeReply,
    ResourceCommandFuture, TokioAsyncExecutor,
};
use mutsuki_runtime_sdk::{LoadedPlugin, RuntimeClientRef};
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinHandle;

use crate::change_recorder::ChangeRecorder;
use crate::engine::main_session_of;

/// Calls of one kind of tool that run at the same time. Each kind has its own limit, because a
/// subagent waits for the tools it calls.
const MAX_RUNNING_CALLS: usize = 16;
/// Calls of one kind that may wait for their turn outside the scheduler.
const MAX_ACCEPTED_CALLS: usize = 256;

/// Comes after the id of the calling task in the id of a call.
const CHILD_CALL: &str = ":call:";

type RunCall =
    dyn Fn(RunnerContext, WorkBatch) -> RuntimeResult<CompletionBatch> + Send + Sync + 'static;
/// Whether the subagent with this session was stopped.
type IsStopped = dyn Fn(&str) -> bool + Send + Sync;
type ParentSessions = Option<Arc<RwLock<HashMap<String, String>>>>;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Calls by conversation, in the order in which they were made. Only the first one may run.
#[derive(Default)]
struct Queues {
    next_id: AtomicU64,
    waiting: Mutex<HashMap<String, VecDeque<QueuedCall>>>,
}

struct QueuedCall {
    id: u64,
    start: Option<oneshot::Sender<()>>,
}

impl QueuedCall {
    fn start(&mut self) {
        if let Some(start) = self.start.take() {
            let _ = start.send(());
        }
    }
}

impl Queues {
    fn enter(self: &Arc<Self>, conversation: String) -> (Arc<Place>, oneshot::Receiver<()>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (start, turn) = oneshot::channel();
        let mut call = QueuedCall {
            id,
            start: Some(start),
        };
        let mut waiting = lock(&self.waiting);
        let queue = waiting.entry(conversation.clone()).or_default();
        if queue.is_empty() {
            call.start();
        }
        queue.push_back(call);
        drop(waiting);
        let place = Place {
            queues: Arc::clone(self),
            conversation,
            id,
        };
        (Arc::new(place), turn)
    }
}

/// The next call of the conversation starts when this is dropped.
struct Place {
    queues: Arc<Queues>,
    conversation: String,
    id: u64,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut waiting = lock(&self.queues.waiting);
        let Some(queue) = waiting.get_mut(&self.conversation) else {
            return;
        };
        queue.retain(|call| call.id != self.id);
        if let Some(next) = queue.front_mut() {
            next.start();
        } else {
            waiting.remove(&self.conversation);
        }
    }
}

/// Runs the tools of all conversations of one engine.
#[derive(Clone)]
pub(crate) struct ConversationTools {
    client: RuntimeClientRef,
    parent_sessions: ParentSessions,
    recorder: Arc<ChangeRecorder>,
    is_stopped: Arc<IsStopped>,
    /// Places of calls whose result the runtime does not know yet, by invocation.
    unreported: Arc<Mutex<HashMap<String, Arc<Place>>>>,
}

impl ConversationTools {
    pub(crate) fn new(
        client: RuntimeClientRef,
        parent_sessions: ParentSessions,
        recorder: Arc<ChangeRecorder>,
        is_stopped: Arc<IsStopped>,
    ) -> Self {
        Self {
            client,
            parent_sessions,
            recorder,
            is_stopped,
            unreported: Arc::default(),
        }
    }

    /// The same, but a subagent does not wait for the calls of the conversation it works for.
    pub(crate) fn by_session(&self) -> Self {
        Self {
            parent_sessions: None,
            ..self.clone()
        }
    }

    /// Replaces the runner of `loaded`, which works on one call at a time, with copies of `runner`.
    pub(crate) fn spread<R>(&self, mut loaded: LoadedPlugin, runner: R) -> LoadedPlugin
    where
        R: Runner + Clone + Sync + 'static,
    {
        let id = runner.descriptor().runner_id.clone();
        loaded
            .runners
            .retain(|existing| existing.descriptor().runner_id != id);
        let descriptor = runner.descriptor().clone();
        let recorder = Arc::clone(&self.recorder);
        let handler = self.handler(descriptor, move |ctx, batch| {
            recorder.run_tool(&batch, || runner.clone().run_batch(ctx, batch.clone()))
        });
        replace_descriptor(&mut loaded.manifest, handler.descriptor());
        loaded.async_handlers.push(handler);
        loaded
    }

    pub(crate) fn handler(
        &self,
        mut descriptor: RunnerDescriptor,
        run: impl Fn(RunnerContext, WorkBatch) -> RuntimeResult<CompletionBatch> + Send + Sync + 'static,
    ) -> Arc<dyn AsyncBatchHandler> {
        // Stopping a call stops the whole batch it runs in.
        descriptor.batch.max_batch_entries = 1;
        descriptor.batch.preferred_batch_size = 1;
        descriptor.invocation_mode = InvocationMode::AsyncReentrant;
        descriptor.concurrency = RunnerConcurrency::Reentrant {
            max_inflight_batches: MAX_ACCEPTED_CALLS,
            max_inflight_entries: MAX_ACCEPTED_CALLS,
        };
        descriptor.batch.max_inflight_batches = MAX_ACCEPTED_CALLS;
        Arc::new(SpreadCalls {
            descriptor,
            tools: self.clone(),
            queues: Arc::default(),
            running: Arc::new(Semaphore::new(MAX_RUNNING_CALLS)),
            run: Arc::new(run),
        })
    }

    pub(crate) fn executor(&self, inner: TokioAsyncExecutor) -> Arc<dyn AsyncExecutor> {
        Arc::new(OrderedExecutor {
            inner,
            unreported: Arc::clone(&self.unreported),
        })
    }

    /// The runtime cancels only the call a turn waits for, not the ones after it in the answer, nor
    /// those of the subagents.
    fn is_turn_over(&self, batch: &WorkBatch) -> bool {
        if session_of(batch).is_some_and(|session| (self.is_stopped)(&session)) {
            return true;
        }
        let Some((turn, _)) = batch
            .entries
            .first()
            .and_then(|entry| entry.task_id.as_str().split_once(CHILD_CALL))
        else {
            return false;
        };
        is_task_over(&self.client, turn.into(), AGENT_RUN_PROTOCOL)
    }

    /// Subagents share the queue of the conversation that started them.
    fn conversation_of(&self, batch: &WorkBatch) -> Option<String> {
        let session = session_of(batch)?;
        Some(main_session_of(self.parent_sessions.as_ref(), &session))
    }
}

fn session_of(batch: &WorkBatch) -> Option<String> {
    let entry = batch.entries.first()?;
    let task = batch.payload_task(entry.payload_index).ok()?;
    let payload: serde_json::Value = task.payload.clone().into();
    Some(payload.get("session_id")?.as_str()?.to_owned())
}

pub(crate) fn is_task_over(client: &RuntimeClientRef, task_id: TaskId, protocol: &str) -> bool {
    let task = TaskHandle {
        task_id,
        protocol_id: protocol.into(),
        target_binding_id: None,
        cancel_policy: CancelPolicy::Cascade,
        trace_id: None,
        correlation_id: None,
    };
    !matches!(client.task_outcome(&task), Ok(None))
}

struct SpreadCalls {
    descriptor: RunnerDescriptor,
    tools: ConversationTools,
    queues: Arc<Queues>,
    running: Arc<Semaphore>,
    run: Arc<RunCall>,
}

impl AsyncBatchHandler for SpreadCalls {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    fn run_batch(&self, ctx: RunnerContext, batch: WorkBatch) -> AsyncCompletionFuture {
        let queued = self.tools.conversation_of(&batch).map(|conversation| {
            let (place, turn) = self.queues.enter(conversation);
            lock(&self.tools.unreported).insert(ctx.invocation_id.clone(), Arc::clone(&place));
            (place, turn)
        });
        let running = Arc::clone(&self.running);
        let run = Arc::clone(&self.run);
        let tools = self.tools.clone();
        Box::pin(async move {
            let place = match queued {
                Some((place, turn)) => {
                    let _ = turn.await;
                    Some(place)
                }
                None => None,
            };
            let permit = running.acquire_owned().await;
            // A stopped call that already runs keeps its place until it really ended.
            let mut call = StopUnstarted(tokio::task::spawn_blocking(move || {
                let _held = (place, permit);
                if tools.is_turn_over(&batch) {
                    return Err(RuntimeFailure::new(RuntimeError::new(
                        "task.cancelled",
                        "lilia.harness",
                        "conversation_tools",
                    )));
                }
                run(ctx, batch)
            }));
            match (&mut call.0).await {
                Ok(result) => result,
                Err(error) => std::panic::resume_unwind(error.into_panic()),
            }
        })
    }
}

struct StopUnstarted<T>(JoinHandle<T>);

impl<T> Drop for StopUnstarted<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Gives up the place of a call only after its result was reported, so that the calls that follow
/// from it reach the runtime in the same order.
#[derive(Debug)]
struct OrderedExecutor {
    inner: TokioAsyncExecutor,
    unreported: Arc<Mutex<HashMap<String, Arc<Place>>>>,
}

impl std::fmt::Debug for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Place")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

fn release(unreported: &Mutex<HashMap<String, Arc<Place>>>, invocation_id: &str) {
    let place = lock(unreported).remove(invocation_id);
    drop(place);
}

impl AsyncExecutor for OrderedExecutor {
    fn spawn(
        &self,
        invocation: AsyncInvocation,
        future: AsyncCompletionFuture,
        events: AsyncEventSink,
    ) -> RuntimeResult<AsyncInvocationHandle> {
        let id = invocation.invocation_id.clone();
        let unreported = Arc::clone(&self.unreported);
        let reported = {
            let id = id.clone();
            Arc::new(move |event| {
                let is_last = !matches!(event, AsyncExecutorEvent::Started(_));
                events(event);
                if is_last {
                    release(&unreported, &id);
                }
            })
        };
        self.inner
            .spawn(invocation, future, reported)
            .inspect_err(|_| release(&self.unreported, &id))
    }

    fn cancel(&self, handle: &AsyncInvocationHandle) -> RuntimeResult<bool> {
        self.inner.cancel(handle)
    }

    fn spawn_resource(
        &self,
        invocation: AsyncInvocation,
        future: ResourceCommandFuture,
        reply: oneshot::Sender<RuntimeResult<HostRuntimeReply>>,
        events: AsyncEventSink,
    ) -> RuntimeResult<AsyncInvocationHandle> {
        self.inner.spawn_resource(invocation, future, reply, events)
    }

    fn cancel_all(&self) -> RuntimeResult<usize> {
        self.inner.cancel_all()
    }

    fn snapshot(&self) -> AsyncExecutorSnapshot {
        self.inner.snapshot()
    }
}

pub(crate) fn replace_descriptor(manifest: &mut PluginManifest, descriptor: &RunnerDescriptor) {
    for provided in &mut manifest.provides.runners {
        if provided.runner_id == descriptor.runner_id {
            *provided = descriptor.clone();
        }
    }
}
