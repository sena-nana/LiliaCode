//! 桌面界面发起的后台工作的唯一入口，见 `docs/design/product-domain-architecture.md` 第 5 节。

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lilia_harness::HarnessError;
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui_platform::WindowId;
use nana_ui_platform::host::WindowCommand;

use super::{DesktopError, LiliaDesktopApp};
use crate::messages::DesktopMessage;
use crate::store::active_workspace_id;

const MAX_WORKERS: usize = 8;
/// Leaves workers free for short tasks while transfers and model requests run.
const MAX_SLOW_WORKERS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TaskScope {
    Window(WindowId),
    Project(String),
}

/// Tasks whose keys share an operation are ordered by their [`Policy`]; use one policy per operation.
#[derive(Clone, Debug)]
pub(super) struct TaskKey {
    scope: TaskScope,
    operations: Vec<&'static str>,
    project: Option<String>,
    resource: Option<PathBuf>,
}

impl TaskKey {
    fn new(scope: TaskScope, operation: &'static str) -> Self {
        Self {
            scope,
            operations: vec![operation],
            project: None,
            resource: None,
        }
    }

    /// For results only this window shows. Cancelled when the window closes.
    pub(super) fn window(window: WindowId, operation: &'static str) -> Self {
        Self::new(TaskScope::Window(window), operation)
    }

    /// For work that belongs to the project. It outlives the window that started it.
    pub(super) fn project(project: impl Into<String>, operation: &'static str) -> Self {
        Self::new(TaskScope::Project(project.into()), operation)
    }

    /// The project a window task reads. Its result is stale once the window shows another one.
    pub(super) fn viewing(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    /// Orders by `resource` instead of by scope, for resources several scopes can share.
    pub(super) fn exclusive_on(mut self, resource: PathBuf) -> Self {
        self.resource = Some(resource);
        self
    }

    /// The task also takes part in `operation`, so it waits for and holds back its tasks too.
    pub(super) fn also(mut self, operation: &'static str) -> Self {
        self.operations.push(operation);
        self
    }

    fn same_slot(&self, other: &Self) -> bool {
        self.operations
            .iter()
            .any(|operation| other.operations.contains(operation))
            && match (&self.resource, &other.resource) {
                (Some(a), Some(b)) => a == b,
                (None, None) => self.scope == other.scope,
                _ => false,
            }
    }

    fn belongs_to(&self, scope: &TaskScope) -> bool {
        self.scope == *scope
            || matches!(scope, TaskScope::Project(id) if self.project.as_ref() == Some(id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Policy {
    /// The newest request wins. Only for work without side effects.
    ReplacePrevious,
    /// One at a time in submission order, never dropped for a newer one.
    Queue,
    IgnoreNew,
}

const LIVE: u8 = 0;
const DETACHED: u8 = 1;
const CANCELLED: u8 = 2;
const SUPERSEDED: u8 = 3;

/// Identity of one run: starting a newer run marks the older run's token, never its own.
#[derive(Clone, Default)]
pub(super) struct CancelToken(Arc<AtomicU8>);

impl CancelToken {
    pub(super) fn is_cancelled(&self) -> bool {
        self.state() >= CANCELLED
    }

    fn state(&self) -> u8 {
        self.0.load(Ordering::Acquire)
    }

    fn raise(&self, state: u8) {
        self.0.fetch_max(state, Ordering::AcqRel);
    }
}

/// What the window that started the task should do. `messages` run before `error` is shown.
#[derive(Default)]
pub(super) struct TaskOutcome {
    messages: Vec<DesktopMessage>,
    error: Option<HarnessError>,
    error_shown: bool,
}

impl TaskOutcome {
    pub(super) fn done(message: impl Into<DesktopMessage>) -> Self {
        Self::default().with(message)
    }

    pub(super) fn failed(error: HarnessError) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }

    pub(super) fn with(mut self, message: impl Into<DesktopMessage>) -> Self {
        self.messages.push(message.into());
        self
    }

    /// The messages already present the error, so no toast is added.
    pub(super) fn shown_by_messages(mut self) -> Self {
        self.error_shown = true;
        self
    }
}

type Work = Box<dyn FnOnce(&CancelToken) -> TaskOutcome + Send>;
type After = Box<dyn FnOnce(&mut LiliaDesktopApp, bool) + Send>;
type Dispatch = Arc<dyn Fn(DesktopMessage) + Send + Sync>;

pub(super) struct Task {
    window: WindowId,
    key: TaskKey,
    policy: Policy,
    slow: bool,
    transfer: bool,
    only_reads: bool,
    token: CancelToken,
    work: Work,
    after: Option<After>,
}

impl Task {
    pub(super) fn new(
        window: WindowId,
        key: TaskKey,
        policy: Policy,
        work: impl FnOnce(&CancelToken) -> TaskOutcome + Send + 'static,
    ) -> Self {
        Self {
            window,
            key,
            policy,
            slow: false,
            transfer: false,
            only_reads: false,
            token: CancelToken::default(),
            work: Box::new(work),
            after: None,
        }
    }

    /// Network, model or hook-running work.
    pub(super) fn slow(mut self, slow: bool) -> Self {
        self.slow = slow;
        self
    }

    /// Waits for another computer, so the end of the session does not wait for it.
    pub(super) fn transfer(mut self, transfer: bool) -> Self {
        self.transfer = transfer;
        self
    }

    /// Is queued for the order alone: nothing is lost when the app closes before it ends.
    pub(super) fn only_reads(mut self, only_reads: bool) -> Self {
        self.only_reads = only_reads;
        self
    }

    /// Runs on the UI thread once the task ends, even if its window or project is gone. The flag
    /// tells whether the window handled the outcome. Skipped only when a newer run took over.
    pub(super) fn after(
        mut self,
        after: impl FnOnce(&mut LiliaDesktopApp, bool) + Send + 'static,
    ) -> Self {
        self.after = Some(Box::new(after));
        self
    }
}

struct Entry {
    id: u64,
    window: WindowId,
    key: TaskKey,
    slow: bool,
    transfer: bool,
    only_reads: bool,
    policy: Policy,
    token: CancelToken,
}

struct Finished {
    entry: Entry,
    /// `None` when the work never ran.
    outcome: Option<std::thread::Result<TaskOutcome>>,
    after: Option<After>,
}

type Pending = (Entry, Work, Option<After>);

struct State {
    next_id: u64,
    pending: VecDeque<Pending>,
    running: Vec<Entry>,
    finished: VecDeque<Finished>,
    workers: usize,
    max_workers: usize,
    max_slow: usize,
    windows: BTreeMap<WindowId, Dispatch>,
}

impl State {
    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.pending
            .iter()
            .map(|(entry, ..)| entry)
            .chain(&self.running)
            .chain(self.finished.iter().map(|finished| &finished.entry))
    }

    fn writes(&self) -> impl Iterator<Item = &Entry> {
        let pending = self.pending.iter().map(|(entry, ..)| entry);
        let unfinished = self.running.iter().chain(pending);
        unfinished.filter(|entry| {
            entry.policy == Policy::Queue && !entry.only_reads && !entry.token.is_cancelled()
        })
    }

    fn next_ready(&self) -> Option<usize> {
        let slow_full = self.running.iter().filter(|entry| entry.slow).count() >= self.max_slow;
        let mut held: Vec<&TaskKey> = self
            .running
            .iter()
            .filter(|entry| entry.policy == Policy::Queue)
            .map(|entry| &entry.key)
            .collect();
        for (index, (entry, ..)) in self.pending.iter().enumerate() {
            let queued = entry.policy == Policy::Queue;
            let waits = queued && held.iter().any(|key| key.same_slot(&entry.key));
            if !waits && !(entry.slow && slow_full && !entry.token.is_cancelled()) {
                return Some(index);
            }
            if queued {
                held.push(&entry.key);
            }
        }
        None
    }

    fn take_next(&mut self) -> Option<Pending> {
        let (entry, work, after) = self.pending.remove(self.next_ready()?)?;
        self.running.push(Entry {
            key: entry.key.clone(),
            token: entry.token.clone(),
            ..entry
        });
        Some((entry, work, after))
    }

    fn reserve_worker(&mut self) -> bool {
        let free = self.workers < self.max_workers;
        self.workers += usize::from(free);
        free
    }

    /// The dispatcher that will look at `finished` results of `window`.
    fn receiver(&self, window: WindowId) -> Option<Dispatch> {
        self.windows
            .get(&window)
            .or_else(|| self.windows.values().next())
            .cloned()
    }
}

pub(super) struct TaskExecutor(Arc<Mutex<State>>);

impl Default for TaskExecutor {
    fn default() -> Self {
        Self::with_limits(MAX_WORKERS, MAX_SLOW_WORKERS)
    }
}

impl TaskExecutor {
    fn with_limits(max_workers: usize, max_slow: usize) -> Self {
        Self(Arc::new(Mutex::new(State {
            next_id: 0,
            pending: VecDeque::new(),
            running: Vec::new(),
            finished: VecDeque::new(),
            workers: 0,
            max_workers,
            max_slow,
            windows: BTreeMap::new(),
        })))
    }

    pub(super) fn attach(
        &self,
        window: WindowId,
        dispatch: impl Fn(DesktopMessage) + Send + Sync + 'static,
    ) {
        lock(&self.0).windows.insert(window, Arc::new(dispatch));
    }

    fn is_attached(&self, window: WindowId) -> bool {
        lock(&self.0).windows.contains_key(&window)
    }

    pub(super) fn dispatch(&self, window: WindowId, message: impl Into<DesktopMessage>) {
        let dispatch = lock(&self.0).windows.get(&window).cloned();
        if let Some(dispatch) = dispatch {
            dispatch(message.into());
        }
    }

    /// Reaches every window that is open when it is called.
    pub(super) fn all_windows(&self) -> impl Fn(&dyn Fn() -> DesktopMessage) + Send + 'static {
        let state = Arc::clone(&self.0);
        move |message| {
            let windows: Vec<Dispatch> = lock(&state).windows.values().cloned().collect();
            for dispatch in windows {
                dispatch(message());
            }
        }
    }

    fn submit(&self, task: Task) {
        let spawn = {
            let mut state = lock(&self.0);
            match task.policy {
                Policy::ReplacePrevious => {
                    supersede(&state, &task.key);
                }
                Policy::IgnoreNew
                    if state.entries().any(|entry| {
                        entry.key.same_slot(&task.key) && entry.token.state() == LIVE
                    }) =>
                {
                    return;
                }
                Policy::IgnoreNew | Policy::Queue => {}
            }
            let id = state.next_id;
            state.next_id += 1;
            let entry = Entry {
                id,
                window: task.window,
                key: task.key,
                slow: task.slow,
                transfer: task.transfer,
                only_reads: task.only_reads,
                policy: task.policy,
                token: task.token,
            };
            state.pending.push_back((entry, task.work, task.after));
            state.reserve_worker()
        };
        if spawn && !start_worker(&self.0) {
            run_pending(&self.0);
        }
    }

    pub(super) fn has_unfinished_writes(&self) -> bool {
        lock(&self.0).writes().next().is_some()
    }

    /// Whether a write is unfinished that neither is a transfer nor waits for one.
    pub(super) fn is_saving(&self) -> bool {
        let state = lock(&self.0);
        let mut held: Vec<&TaskKey> = Vec::new();
        for entry in state.writes() {
            if !entry.transfer && !held.iter().any(|key| key.same_slot(&entry.key)) {
                return true;
            }
            held.push(&entry.key);
        }
        false
    }

    /// Whether a queued task with `key` would have to wait, or has a result not yet shown.
    pub(super) fn is_busy(&self, key: &TaskKey) -> bool {
        lock(&self.0)
            .entries()
            .any(|entry| entry.policy == Policy::Queue && entry.key.same_slot(key))
    }

    /// Discards results of `key` that have not reached the UI yet. Tells whether there were any.
    pub(super) fn supersede(&self, key: &TaskKey) -> bool {
        supersede(&lock(&self.0), key)
    }

    /// Cancels every task of `scope`. Work already past the point of stopping completes and only
    /// its window callback is dropped.
    pub(super) fn cancel(&self, scope: &TaskScope) {
        for entry in lock(&self.0).entries() {
            if entry.key.belongs_to(scope) {
                entry.token.raise(CANCELLED);
            }
        }
    }

    /// Cancels the window's own tasks. Project tasks it started still run.
    pub(super) fn close_window(&self, window: WindowId) {
        self.cancel(&TaskScope::Window(window));
        let orphaned = {
            let mut state = lock(&self.0);
            state.windows.remove(&window);
            for entry in state.entries().filter(|entry| entry.window == window) {
                entry.token.raise(DETACHED);
            }
            let has_results = state
                .finished
                .iter()
                .any(|finished| finished.entry.window == window);
            has_results.then(|| state.receiver(window)).flatten()
        };
        if let Some(dispatch) = orphaned {
            dispatch(DesktopMessage::BackgroundTasksFinished);
        }
    }

    fn pop_finished(&self, window: WindowId) -> Option<Finished> {
        let mut state = lock(&self.0);
        let index = state.finished.iter().position(|finished| {
            finished.entry.window == window || !state.windows.contains_key(&finished.entry.window)
        })?;
        state.finished.remove(index)
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn supersede(state: &State, key: &TaskKey) -> bool {
    let mut any = false;
    for entry in state.entries() {
        if entry.policy != Policy::Queue && entry.key.same_slot(key) {
            any |= entry.token.state() == LIVE;
            entry.token.raise(SUPERSEDED);
        }
    }
    any
}

fn start_worker(shared: &Arc<Mutex<State>>) -> bool {
    let state = Arc::clone(shared);
    std::thread::Builder::new()
        .name(String::from("lilia-ui-task"))
        .spawn(move || run_pending(&state))
        .is_ok()
}

fn run_pending(shared: &Arc<Mutex<State>>) {
    loop {
        let ((entry, work, after), more) = {
            let mut state = lock(shared);
            let Some(next) = state.take_next() else {
                state.workers -= 1;
                return;
            };
            // The task that just finished may have unblocked several others.
            let more = state.next_ready().is_some() && state.reserve_worker();
            (next, more)
        };
        if more && !start_worker(shared) {
            lock(shared).workers -= 1;
        }
        let outcome = (!entry.token.is_cancelled())
            .then(|| catch_unwind(AssertUnwindSafe(|| work(&entry.token))));
        let dispatch = {
            let mut state = lock(shared);
            state.running.retain(|running| running.id != entry.id);
            let dispatch = state.receiver(entry.window);
            state.finished.push_back(Finished {
                entry,
                outcome,
                after,
            });
            dispatch
        };
        if let Some(dispatch) = dispatch {
            dispatch(DesktopMessage::BackgroundTasksFinished);
        }
    }
}

impl LiliaDesktopApp {
    /// Runs `task` in the background, or in place when the window has no event loop to return to.
    pub(super) fn run_task(
        &mut self,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task: Task,
    ) -> Result<(), DesktopError> {
        if self.tasks.is_attached(task.window) {
            self.tasks.submit(task);
            return Ok(());
        }
        let outcome = (task.work)(&task.token);
        for message in outcome.messages {
            let mut commands = self.process_desktop_message(task.window, cx, context, message)?;
            self.ui.pending_window_commands.append(&mut commands);
        }
        if let Some(after) = task.after {
            after(self, true);
        }
        outcome.error.map_or(Ok(()), |error| Err(error.into()))
    }

    pub(super) fn finish_background_tasks(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Vec<WindowCommand> {
        let mut commands = Vec::new();
        while let Some(finished) = self.tasks.pop_finished(window_id) {
            let state = finished.entry.token.state();
            if state == SUPERSEDED {
                continue;
            }
            let wanted = state == LIVE
                && finished.entry.window == window_id
                && self.windows.get(&window_id).is_some_and(|session| {
                    finished
                        .entry
                        .key
                        .project
                        .as_ref()
                        .is_none_or(|project| active_workspace_id(session.store) == *project)
                });
            let mut handled = false;
            match finished.outcome.filter(|_| wanted) {
                Some(Ok(outcome)) => {
                    handled = true;
                    for message in outcome.messages {
                        match self.process_desktop_message(window_id, cx, context, message) {
                            Ok(mut more) => commands.append(&mut more),
                            Err(err) => self.record_error_status(window_id, cx, &err),
                        }
                    }
                    if let Some(error) = outcome.error.filter(|_| !outcome.error_shown) {
                        self.record_error_status(window_id, cx, &error.into());
                    }
                }
                Some(Err(_)) => {
                    let error = HarnessError::Agent(String::from("操作意外中断，请重试"));
                    self.record_error_status(window_id, cx, &error.into());
                }
                None => {}
            }
            if let Some(after) = finished.after {
                after(self, handled);
            }
        }
        commands
    }
}

#[cfg(test)]
mod tests;
