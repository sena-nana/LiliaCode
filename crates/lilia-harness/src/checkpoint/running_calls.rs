//! Who changed what while calls run beside each other, see `docs/design/v2-harness-architecture.md`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use super::command_snapshot::{Difference, Seen, WorkspaceExecSnapshot, is_same_seen};
use super::entries::{overlap, slashed};
use super::ownership::{EntryState, Touch};
use crate::conversation_tools::lock;

/// Every look at the directories in which calls run, in the order in which they were taken.
#[derive(Default)]
pub(super) struct RunningCalls {
    state: Mutex<State>,
    released: Condvar,
}

#[derive(Default)]
struct State {
    /// Directories in which somebody changes files or looks at them.
    held: Vec<PathBuf>,
    next_number: u64,
    running: Vec<Arc<Call>>,
    looks: Vec<Arc<Look>>,
    /// The last snapshot of each directory, which the next look is compared with.
    latest: HashMap<PathBuf, Arc<WorkspaceExecSnapshot>>,
}

struct Call {
    /// The number of the look with which it began.
    id: u64,
    conversation: String,
    root: PathBuf,
    began_at: Option<SystemTime>,
}

struct Look {
    number: u64,
    root: PathBuf,
    event: Event,
}

enum Event {
    Began(Arc<Call>, Sight),
    /// Without a sight if nobody could look.
    Ended(u64, Option<Sight>),
    /// Something that nothing else ran beside.
    Changed {
        conversation: String,
        before: Box<WorkspaceExecSnapshot>,
        after: Box<WorkspaceExecSnapshot>,
    },
}

enum Sight {
    Whole(Arc<WorkspaceExecSnapshot>),
    /// Compared with the look before it at the same directory: whole ones would fill the memory
    /// while many short calls run beside a long one.
    Since(Difference),
}

impl Sight {
    fn new(now: &Arc<WorkspaceExecSnapshot>, latest: Option<&Arc<WorkspaceExecSnapshot>>) -> Self {
        latest.map_or_else(
            || Self::Whole(Arc::clone(now)),
            |latest| Self::Since(now.since(latest)),
        )
    }

    fn taken_at(&self) -> Option<SystemTime> {
        match self {
            Self::Whole(snapshot) => snapshot.taken_at,
            Self::Since(difference) => difference.taken_at,
        }
    }
}

/// What `rel` in `root` is called in `other`.
fn name_in<'a>(root: &Path, rel: &'a str, other: &Path) -> Option<Cow<'a, str>> {
    if root == other {
        return Some(Cow::Borrowed(rel));
    }
    let path = root.join(rel);
    Some(Cow::Owned(slashed(path.strip_prefix(other).ok()?)?))
}

pub(super) struct Held<'a> {
    calls: &'a RunningCalls,
    root: &'a Path,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.calls.state);
        if let Some(at) = state.held.iter().position(|root| root == self.root) {
            state.held.swap_remove(at);
        }
        self.calls.released.notify_all();
    }
}

impl Held<'_> {
    /// Runs `change`, which changes nothing but `names`. Returns what was there before and after.
    pub(super) fn change<T>(
        &self,
        conversation: &str,
        names: BTreeSet<String>,
        change: impl FnOnce() -> T,
    ) -> (WorkspaceExecSnapshot, WorkspaceExecSnapshot, T) {
        let is_watched = !lock(&self.calls.state).beside(self.root).is_empty();
        let look = || WorkspaceExecSnapshot::take_at(self.root, names.clone(), is_watched);
        let before = look();
        let result = change();
        let after = look();
        if is_watched {
            let changed = Event::Changed {
                conversation: conversation.to_owned(),
                before: Box::new(before.clone()),
                after: Box::new(after.clone()),
            };
            lock(&self.calls.state).push(self.root, changed);
        }
        (before, after, result)
    }
}

impl State {
    fn beside(&self, root: &Path) -> Vec<Arc<Call>> {
        let overlapping = self.running.iter().filter(|call| overlap(&call.root, root));
        overlapping.cloned().collect()
    }

    fn push(&mut self, root: &Path, event: Event) {
        self.looks.push(Arc::new(Look {
            number: self.next_number,
            root: root.to_path_buf(),
            event,
        }));
        self.next_number += 1;
        self.forget();
    }

    /// Drops what no running call needs to tell its changes from those of others.
    fn forget(&mut self) {
        let running = &self.running;
        self.looks.retain(|look| {
            running
                .iter()
                .any(|call| call.id < look.number && overlap(&call.root, &look.root))
        });
        let looks = &self.looks;
        self.latest.retain(|root, _| {
            let roots = running.iter().map(|call| &call.root);
            roots
                .chain(looks.iter().map(|look| &look.root))
                .any(|used| used == root)
        });
    }

    fn end(&mut self, call: &Call, after: Option<Sight>) {
        self.running.retain(|running| running.id != call.id);
        self.push(&call.root, Event::Ended(call.id, after));
    }
}

impl RunningCalls {
    /// Nobody else looks at `root` or changes something in it with a tool until this is dropped.
    /// Must not wait for the checkpoints on the disk.
    pub(super) fn hold<'a>(&'a self, root: &'a Path) -> Held<'a> {
        let state = lock(&self.state);
        let is_held = |state: &mut State| state.held.iter().any(|held| overlap(held, root));
        let mut state: MutexGuard<'_, State> = self
            .released
            .wait_while(state, is_held)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.held.push(root.to_path_buf());
        Held { calls: self, root }
    }

    /// `look` gets the last snapshot of the same directory.
    pub(super) fn begin(
        self: &Arc<Self>,
        root: &Path,
        conversation: &str,
        look: impl FnOnce(Option<&WorkspaceExecSnapshot>) -> WorkspaceExecSnapshot,
    ) -> RunningCall {
        let _held = self.hold(root);
        let (before, sight) = self.look(root, look);
        let mut state = lock(&self.state);
        let beside = state.beside(root);
        let call = Arc::new(Call {
            id: state.next_number,
            conversation: conversation.to_owned(),
            root: root.to_path_buf(),
            began_at: before.taken_at,
        });
        state.running.push(Arc::clone(&call));
        state.push(root, Event::Began(Arc::clone(&call), sight));
        RunningCall {
            calls: Arc::clone(self),
            call,
            before,
            beside,
            is_over: false,
        }
    }

    /// Must be called while `root` is held.
    fn look(
        &self,
        root: &Path,
        look: impl FnOnce(Option<&WorkspaceExecSnapshot>) -> WorkspaceExecSnapshot,
    ) -> (Arc<WorkspaceExecSnapshot>, Sight) {
        let latest = lock(&self.state).latest.get(root).cloned();
        let now = Arc::new(look(latest.as_deref()));
        let sight = Sight::new(&now, latest.as_ref());
        let mut state = lock(&self.state);
        state.latest.insert(root.to_path_buf(), Arc::clone(&now));
        (now, sight)
    }

    /// Since when a command of another conversation runs in `root`.
    pub(super) fn others_since(&self, root: &Path, conversation: &str) -> Option<SystemTime> {
        lock(&self.state)
            .beside(root)
            .iter()
            .filter(|call| call.conversation != conversation)
            .filter_map(|call| call.began_at)
            .min()
    }
}

/// A call that others can run beside. [`Self::end`] tells what it changed.
pub(super) struct RunningCall {
    calls: Arc<RunningCalls>,
    call: Arc<Call>,
    before: Arc<WorkspaceExecSnapshot>,
    /// What ran already when it began.
    beside: Vec<Arc<Call>>,
    is_over: bool,
}

impl Drop for RunningCall {
    fn drop(&mut self) {
        if !self.is_over {
            lock(&self.calls.state).end(&self.call, None);
        }
    }
}

impl RunningCall {
    /// When the look with which it began was taken.
    pub(super) fn began_at(&self) -> Option<SystemTime> {
        self.call.began_at
    }

    pub(super) fn end(
        mut self,
        look: impl FnOnce(Option<&WorkspaceExecSnapshot>) -> WorkspaceExecSnapshot,
    ) -> CallWindow {
        let calls = Arc::clone(&self.calls);
        let call = Arc::clone(&self.call);
        let _held = calls.hold(&call.root);
        let (after, sight) = calls.look(&call.root, look);
        let mut state = lock(&calls.state);
        let looks = state
            .looks
            .iter()
            .filter(|look| look.number > call.id && overlap(&look.root, &call.root));
        let looks = looks.cloned().collect();
        state.end(&call, Some(sight));
        self.is_over = true;
        CallWindow {
            call: Arc::clone(&call),
            before: Arc::clone(&self.before),
            beside: std::mem::take(&mut self.beside),
            looks,
            after,
        }
    }
}

/// Everything seen from the beginning of a call to its end.
pub(super) struct CallWindow {
    call: Arc<Call>,
    before: Arc<WorkspaceExecSnapshot>,
    beside: Vec<Arc<Call>>,
    looks: Vec<Arc<Look>>,
    after: Arc<WorkspaceExecSnapshot>,
}

/// How a change of a call came about, for changes that were not only its own.
#[derive(Default)]
pub(super) struct Origin<'a> {
    /// Not only this call changed the path in that time.
    pub(super) is_mixed: bool,
    /// What this call did, each time between two looks.
    pub(super) touches: Vec<Touch>,
    /// What each of `touches` found.
    pub(super) found: Vec<Option<Seen<'a>>>,
}

/// From what to what the calls in `by` changed something.
struct Step<'a> {
    found: Option<Seen<'a>>,
    found_at: Option<SystemTime>,
    left: Option<Seen<'a>>,
    by: StepBy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepBy {
    This,
    /// Another call of the conversation, which records it.
    Own,
    Others,
    /// It cannot be told which of several calls did it.
    Mixed,
}

pub(super) struct OwnChanges<'a> {
    pub(super) before: Cow<'a, WorkspaceExecSnapshot>,
    pub(super) after: Cow<'a, WorkspaceExecSnapshot>,
    pub(super) origins: BTreeMap<String, Origin<'a>>,
}

impl CallWindow {
    /// The snapshots before and after the call as if nobody else had changed anything.
    pub(super) fn own_changes(&self) -> OwnChanges<'_> {
        let mut out = OwnChanges {
            before: Cow::Borrowed(self.before.as_ref()),
            after: Cow::Borrowed(self.after.as_ref()),
            origins: BTreeMap::new(),
        };
        if self.beside.is_empty() && self.looks.is_empty() {
            return out;
        }
        for path in &self.touched() {
            let steps = self.steps(path);
            let is_own = |step: &Step<'_>| matches!(step.by, StepBy::This | StepBy::Mixed);
            let (Some(first), Some(last)) = (
                steps.iter().position(is_own),
                steps.iter().rposition(is_own),
            ) else {
                if !steps.is_empty() {
                    let before = self.before.seen(path).flatten();
                    out.after.to_mut().set(path, before);
                }
                continue;
            };
            if first > 0 {
                out.before.to_mut().set(path, steps[first].found);
            }
            if last + 1 < steps.len() {
                out.after.to_mut().set(path, steps[last].left);
            }
            let own = || steps.iter().filter(|step| is_own(step));
            let origin = Origin {
                is_mixed: steps[first..=last]
                    .iter()
                    .any(|step| step.by != StepBy::This),
                found: own().map(|step| step.found).collect(),
                touches: own()
                    .map(|step| Touch {
                        found: EntryState::of(step.found),
                        left: EntryState::of(step.left),
                        is_mixed: step.by == StepBy::Mixed,
                        is_during_hook: false,
                        moved_to: None,
                        found_at: step.found_at.map_or(0, nanos),
                    })
                    .collect(),
            };
            out.origins.insert(path.clone(), origin);
        }
        out
    }

    /// Everything that changed at any time during the call.
    fn touched(&self) -> BTreeSet<String> {
        let changed = self.before.changed_names(&self.after).into_iter().cloned();
        let mut names: BTreeSet<String> = changed.collect();
        for look in &self.looks {
            match &look.event {
                Event::Changed { before, after, .. } => {
                    let changed = before.changed_names(after).into_iter();
                    let changed =
                        changed.filter_map(|rel| name_in(&look.root, rel, &self.call.root));
                    names.extend(changed.map(Cow::into_owned));
                }
                Event::Began(_, Sight::Since(difference))
                | Event::Ended(_, Some(Sight::Since(difference)))
                    if look.root == self.call.root =>
                {
                    names.extend(difference.names().cloned());
                }
                _ => {}
            }
        }
        names
    }

    /// Every change of `path` with who made it: the one place where this is decided. Between two
    /// looks at the path only calls that ran in that time can have changed it.
    fn steps<'a>(&'a self, path: &str) -> Vec<Step<'a>> {
        let root = &self.call.root;
        let ended: BTreeSet<u64> = self
            .looks
            .iter()
            .filter_map(|look| match look.event {
                Event::Ended(id, _) => Some(id),
                _ => None,
            })
            .collect();
        let blame = |ran: &[&Arc<Call>]| {
            let others = || ran.iter().filter(|call| call.id != self.call.id);
            let is_own = |call: &Call| call.conversation == self.call.conversation;
            if others().any(|call| is_own(call) && ended.contains(&call.id)) {
                StepBy::Own
            } else if others().any(|call| !is_own(call)) {
                StepBy::Mixed
            } else {
                StepBy::This
            }
        };
        let mut steps = Vec::new();
        let mut last = self.before.seen(path).flatten();
        let mut last_at = self.before.taken_at;
        let mut add = |now: Option<Seen<'a>>, at: Option<SystemTime>, by: StepBy| {
            if !is_same_seen(last, now) {
                steps.push(Step {
                    found: last,
                    found_at: last_at,
                    left: now,
                    by,
                });
            }
            (last, last_at) = (now, at);
        };
        let mut running: Vec<&Arc<Call>> = self.beside.iter().chain([&self.call]).collect();
        // What was at the path at the last look at each whole directory.
        let mut whole = HashMap::from([(root.as_path(), self.before.seen(path))]);
        // What ran at any time since the last look at the path.
        let mut ran = running.clone();
        for look in &self.looks {
            let name = name_in(root, path, &look.root);
            let name = name.as_deref();
            let mut seen_whole = |sight: &'a Sight| {
                let name = name?;
                let now = match sight {
                    Sight::Whole(snapshot) => snapshot.seen(name),
                    Sight::Since(difference) => {
                        difference.seen(name, whole.get(look.root.as_path()).copied())?
                    }
                };
                whole.insert(&look.root, now);
                Some((now?, sight.taken_at()))
            };
            match &look.event {
                Event::Began(call, sight) => {
                    if let Some((now, at)) = seen_whole(sight) {
                        add(now, at, blame(&ran));
                        ran.clone_from(&running);
                    }
                    running.push(call);
                    ran.push(call);
                }
                Event::Ended(id, sight) => {
                    running.retain(|call| call.id != *id);
                    if let Some((now, at)) = sight.as_ref().and_then(seen_whole) {
                        add(now, at, blame(&ran));
                        ran.clone_from(&running);
                    }
                }
                Event::Changed {
                    conversation,
                    before,
                    after,
                } => {
                    let seen = |snapshot: &'a WorkspaceExecSnapshot| snapshot.seen(name?);
                    if let (Some(found), Some(left)) = (seen(before), seen(after)) {
                        add(found, before.taken_at, blame(&ran));
                        ran.clone_from(&running);
                        let is_own = *conversation == self.call.conversation;
                        let by = if is_own { StepBy::Own } else { StepBy::Others };
                        add(left, after.taken_at, by);
                    }
                }
            }
        }
        add(
            self.after.seen(path).flatten(),
            self.after.taken_at,
            blame(&ran),
        );
        steps
    }
}

pub(super) fn nanos(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_nanos() as u64
}
