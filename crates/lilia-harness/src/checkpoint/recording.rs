//! Watches the calls that change files and records what each of them changed.

use std::collections::BTreeSet;
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use lilia_plugin_workspace::WorkspaceSandbox;
use serde_json::Value;

use super::command_snapshot::{WorkspaceExecSnapshot, pre_state_of};
use super::entries::{file_state, is_in, is_real_dir, overlap};
use super::ownership::{EntryState, Touch, add_touch};
use super::running_calls::{CallWindow, Origin, nanos};
use super::{
    FILE_CLOCK_DELAY, MAX_EXEC_SNAPSHOT_ENTRIES, MoveRecord, StagedFileSnapshot, StagedPreState,
    TurnCheckpointManifest, WorkspaceCheckpointStore, entry_path, now_unix_ms, save_pre_state,
    unix_ms,
};
use crate::HarnessError;

/// Whose changes a call makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallOwner {
    pub conversation: String,
    /// The session and the turn in which they are recorded, if they are.
    pub turn: Option<(String, String)>,
}

/// Files whose content cannot be saved before a tool changes them.
#[derive(Default)]
struct Unsaved {
    lost: Vec<(String, u64)>,
    files: Vec<StagedFileSnapshot>,
    unknown: Vec<String>,
}

impl Unsaved {
    fn add(&mut self, sandbox: &WorkspaceSandbox, raw: &str) {
        let file = sandbox.resolve_existing(raw).ok().and_then(|path| {
            let meta = fs::metadata(&path).ok().filter(fs::Metadata::is_file)?;
            Some((sandbox.relative_path(&path).ok()?, meta))
        });
        let Some((rel_path, meta)) = file else {
            self.unknown.push(raw.to_owned());
            return;
        };
        self.lost.push((rel_path.clone(), meta.len()));
        self.files.push(StagedFileSnapshot {
            rel_path,
            pre_state: StagedPreState::ExistedUnsaved {
                state: file_state(&meta),
            },
        });
    }
}

/// Which paths the workspace tool `tool_name` changes.
pub(crate) fn tool_targets<'a>(tool_name: &str, input: &'a Value) -> Vec<&'a str> {
    let text = |key: &str| {
        let text = input.get(key)?.as_str()?.trim();
        (!text.is_empty()).then_some(text)
    };
    match tool_name {
        "workspace.write_file"
        | "workspace.edit_file"
        | "workspace.delete_file"
        | "coding.apply_patch" => ["path", "file_path", "target_path"]
            .into_iter()
            .find(|key| input.get(key).is_some())
            .and_then(text)
            .into_iter()
            .collect(),
        "workspace.create_dir" => text("path").into_iter().collect(),
        "workspace.rename_path" => text("from").into_iter().chain(text("to")).collect(),
        _ => Vec::new(),
    }
}

/// What `paths` and the files they lead to are called in the workspace.
fn names_of(sandbox: &WorkspaceSandbox, paths: &[&str]) -> BTreeSet<String> {
    let resolved = paths.iter().filter_map(|raw| {
        let path = sandbox.resolve_for_write(raw).ok()?;
        sandbox.relative_path(&path).ok()
    });
    let itself = paths.iter().filter_map(|raw| entry_path(sandbox, raw).ok());
    resolved.chain(itself).collect()
}

impl WorkspaceCheckpointStore {
    /// Runs a tool that changes nothing but its targets, beside no other tool. `run` also returns
    /// whether the tool succeeded.
    pub fn watch_tool<T>(
        &self,
        sandbox: &WorkspaceSandbox,
        owner: &CallOwner,
        (tool_name, input): (&str, &Value),
        run: impl FnOnce() -> (T, bool),
    ) -> T {
        let targets = tool_targets(tool_name, input);
        let is_move = tool_name == "workspace.rename_path";
        let mut unsaved = Unsaved::default();
        let mut staged = Vec::new();
        let held = self.running_calls.hold(sandbox.root());
        let (before, after, (result, is_done)) =
            held.change(&owner.conversation, names_of(sandbox, &targets), || {
                if let Some((session_id, turn_id)) = &owner.turn {
                    let turn = (session_id.as_str(), turn_id.as_str());
                    staged = self.stage(sandbox, turn, tool_name, &targets, &mut unsaved);
                }
                run()
            });
        drop(held);
        let changed = before.changed_names(&after);
        let Some((session_id, turn_id)) = owner
            .turn
            .as_ref()
            .filter(|_| !targets.is_empty() && (is_done || !changed.is_empty()))
        else {
            return result;
        };
        let turn = (session_id.as_str(), turn_id.as_str());
        let conversation = &owner.conversation;
        let _ = self.record_all(
            sandbox,
            (conversation, turn),
            now_unix_ms(),
            |manifest, dir| {
                let mut first = BTreeSet::new();
                let staged_paths = staged.iter().map(|file| &file.rel_path);
                let paths: BTreeSet<&String> = changed.into_iter().chain(staged_paths).collect();
                for path in paths.into_iter().filter(|_| !is_move) {
                    let (found, left) = (before.state_of(path), after.state_of(path));
                    let touch = Touch {
                        found,
                        left,
                        is_mixed: false,
                        is_during_hook: false,
                        moved_to: None,
                        found_at: before.taken_at.map_or(0, nanos),
                    };
                    if add_touch(&mut manifest.touches, path, touch) {
                        first.insert(path.clone());
                    }
                }
                let mut is_changed = manifest.record_lost(&unsaved.lost);
                for file in unsaved.files {
                    let is_first = first.contains(&file.rel_path);
                    is_changed |= manifest.record(dir, file, is_first)?;
                }
                is_changed |= manifest.record_truncated(&unsaved.unknown);
                for file in staged {
                    let is_first = first.contains(&file.rel_path);
                    is_changed |= manifest.record(dir, file, is_first)?;
                }
                Ok(is_changed || !manifest.touches.is_empty())
            },
        );
        result
    }

    /// Saves what the tool is about to change.
    fn stage(
        &self,
        sandbox: &WorkspaceSandbox,
        turn: (&str, &str),
        tool_name: &str,
        targets: &[&str],
        unsaved: &mut Unsaved,
    ) -> Vec<StagedFileSnapshot> {
        if tool_name == "workspace.rename_path"
            && let [from, to] = targets[..]
            && let Ok(mut moved) = Self::capture_pre_move(sandbox, from, to)
        {
            if Self::capture_pre_mutation(sandbox, to, false).is_err() {
                if let Some(kept) = self.capture_removed_file(sandbox, turn, to)
                    && let StagedPreState::MovedFrom { saved, .. } = &mut moved.pre_state
                {
                    saved.push(kept);
                } else {
                    // It is replaced without a copy.
                    unsaved.add(sandbox, to);
                }
            }
            return vec![moved];
        }
        let is_dir = tool_name == "workspace.create_dir";
        let mut staged = Vec::new();
        for raw_path in targets {
            match Self::capture_pre_mutation(sandbox, raw_path, is_dir) {
                Ok(file) => staged.push(file),
                Err(_) => {
                    let kept = (tool_name == "workspace.delete_file")
                        .then(|| self.capture_removed_file(sandbox, turn, raw_path))
                        .flatten();
                    match kept {
                        Some(kept) => staged.push(kept),
                        None => unsaved.add(sandbox, raw_path),
                    }
                }
            }
        }
        staged
    }

    /// Runs a command, which may change any file.
    pub(crate) fn watch_command<T>(
        &self,
        sandbox: &WorkspaceSandbox,
        owner: &CallOwner,
        run: impl FnOnce() -> T,
    ) -> T {
        self.watch_process(sandbox, owner, None, run)
    }

    /// Runs a hook of a call that changes `targets`. It may change any file, but in most cases only
    /// those that the turn has changed: what else changes meanwhile may be the user's work.
    pub(crate) fn watch_hook<T>(
        &self,
        sandbox: &WorkspaceSandbox,
        owner: &CallOwner,
        targets: &[&str],
        run: impl FnOnce() -> T,
    ) -> T {
        self.watch_process(sandbox, owner, Some(names_of(sandbox, targets)), run)
    }

    fn watch_process<T>(
        &self,
        sandbox: &WorkspaceSandbox,
        owner: &CallOwner,
        hook_targets: Option<BTreeSet<String>>,
        run: impl FnOnce() -> T,
    ) -> T {
        let root = sandbox.root();
        let take = |last: Option<&WorkspaceExecSnapshot>| {
            WorkspaceExecSnapshot::take(sandbox, MAX_EXEC_SNAPSHOT_ENTRIES, last)
        };
        let call = self.running_calls.begin(root, &owner.conversation, take);
        // Otherwise files of the command could seem to be older than the snapshot.
        let since = call.began_at().and_then(|began| began.elapsed().ok());
        std::thread::sleep(FILE_CLOCK_DELAY.saturating_sub(since.unwrap_or_default()));
        let result = run();
        let window = call.end(take);
        let _ = self.record_window(sandbox, owner, &window, hook_targets);
        result
    }

    /// Runs something with which the user changes nothing but `paths`, beside no tool.
    pub fn watch_user<T>(
        &self,
        sandbox: &WorkspaceSandbox,
        paths: &[&str],
        run: impl FnOnce() -> T,
    ) -> T {
        let held = self.running_calls.hold(sandbox.root());
        held.change("", names_of(sandbox, paths), run).2
    }

    pub(super) fn record_window(
        &self,
        sandbox: &WorkspaceSandbox,
        owner: &CallOwner,
        window: &CallWindow,
        hook_targets: Option<BTreeSet<String>>,
    ) -> Result<(), HarnessError> {
        let Some((session_id, turn_id)) = &owner.turn else {
            return Ok(());
        };
        let turn = (session_id.as_str(), turn_id.as_str());
        let mut own = window.own_changes();
        let began = own.before.taken_at;
        self.record_all(
            sandbox,
            (&owner.conversation, turn),
            began.map_or_else(now_unix_ms, unix_ms),
            |manifest, dir| {
                // The turn did not begin later than at the end of that millisecond.
                let turn_began =
                    UNIX_EPOCH + Duration::from_millis(manifest.created_at_unix_ms + 1);
                let mut changes = own.before.changes(sandbox.root(), &own.after, turn_began);
                let mut of_turn =
                    hook_targets.map(|targets| &targets | &manifest.changed_by_turn());
                if let Some(of_turn) = &mut of_turn {
                    // Both ends of a move are kept or undone together.
                    for (from, to) in &changes.moved {
                        if !(of_turn.contains(from) && of_turn.contains(to)) {
                            of_turn.remove(from);
                            of_turn.remove(to);
                        }
                    }
                }
                let is_during_hook =
                    |path: &String| of_turn.as_ref().is_some_and(|own| !own.contains(path));
                for (path, origin) in &mut own.origins {
                    for touch in &mut origin.touches {
                        touch.is_during_hook = is_during_hook(path);
                    }
                }
                // Before the first move, which may have replaced one of them.
                let mut is_changed = manifest.record_truncated(&own.before.truncated_files);
                // What a tool of the turn moved in the meantime is recorded already.
                let moves = manifest
                    .moves
                    .iter()
                    .rposition(|record| record.moved_at < began.map_or(0, nanos))
                    .map_or(0, |last| last + 1)..manifest.moves.len();
                if changes.moves.is_empty() && !moves.is_empty() {
                    let changed: BTreeSet<&String> =
                        changes.states.iter().map(|(path, ..)| path).collect();
                    let is_told = |path: &String, origin: &Origin<'_>| {
                        let is_moved = |record: &MoveRecord| {
                            overlap(path, &record.from) || overlap(path, &record.to)
                        };
                        !changes.unsure.contains(path)
                            && (changed.contains(path)
                                || origin.is_mixed
                                || manifest.moves[moves.clone()].iter().any(is_moved))
                    };
                    let mut told: Vec<_> = own.origins.iter().collect();
                    told.retain(|(path, origin)| is_told(path, origin));
                    let mut placed = BTreeSet::new();
                    for (path, origin) in told {
                        if place_touches(manifest, dir, moves.clone(), path, origin)? {
                            placed.insert(path.clone());
                        }
                    }
                    is_changed |= !placed.is_empty();
                    own.origins.retain(|path, _| !placed.contains(path));
                    changes.states.retain(|(path, ..)| !placed.contains(path));
                    let is_left = |file: &StagedFileSnapshot| !placed.contains(&file.rel_path);
                    changes.touched.retain(is_left);
                }
                for moved in changes.moves {
                    let StagedPreState::MovedFrom { from, .. } = &moved.pre_state else {
                        continue;
                    };
                    let is_mixed = own.origins.iter().any(|(path, origin)| {
                        origin.is_mixed && (is_in(path, from) || is_in(path, &moved.rel_path))
                    });
                    let is_during_hook = is_during_hook(from);
                    is_changed |= manifest.record(dir, moved, false)?;
                    if let Some(record) = manifest.moves.last_mut() {
                        record.is_mixed |= is_mixed;
                        record.is_during_hook = is_during_hook;
                    }
                }
                let mut touches: Vec<(String, Vec<Touch>)> = Vec::new();
                for (path, found, left) in changes.states {
                    let origin = own.origins.remove(&path).unwrap_or_default();
                    let is_whole = matches!(
                        &origin.touches[..],
                        [first, ..] if first.found.is_same(&found)
                    ) && matches!(
                        &origin.touches[..],
                        [.., last] if last.left.is_same(&left)
                    );
                    let whole = || Touch {
                        found,
                        left,
                        is_mixed: origin.is_mixed,
                        is_during_hook: is_during_hook(&path),
                        moved_to: None,
                        found_at: began.map_or(0, nanos),
                    };
                    let by_step = is_whole.then_some(origin.touches);
                    let mut steps = by_step.unwrap_or_else(|| vec![whole()]);
                    if let Some(last) = steps.last_mut() {
                        last.moved_to = changes.moved.remove(&path);
                    }
                    touches.push((path, steps));
                }
                // It ended as it began, but others changed it in between.
                let mut restored = Vec::new();
                for (path, origin) in own.origins {
                    let is_restored = matches!(
                        &origin.touches[..],
                        [first, .., last] if first.found.is_same(&last.left)
                    );
                    if is_restored
                        && origin.is_mixed
                        && let Some(pre_state) = own.before.pre_state(&path)
                    {
                        restored.push(StagedFileSnapshot {
                            rel_path: path.clone(),
                            pre_state,
                        });
                        touches.push((path, origin.touches));
                    }
                }
                let mut first = BTreeSet::new();
                for (path, touches) in touches {
                    is_changed = true;
                    let mut is_between = false;
                    for record in &mut manifest.moves[moves.clone()] {
                        if overlap(&path, &record.from) || overlap(&path, &record.to) {
                            record.is_mixed = true;
                            is_between = true;
                        }
                    }
                    for mut touch in touches {
                        touch.is_mixed |= is_between;
                        if add_touch(&mut manifest.touches, &path, touch) {
                            first.insert(path.clone());
                        }
                    }
                }
                is_changed |= manifest.record_lost(&changes.lost);
                // Before their entries, so that both tell that they appeared but may be old.
                is_changed |= manifest.record_truncated(&changes.unsure);
                for touched in changes.touched.into_iter().chain(restored) {
                    let is_first = first.contains(&touched.rel_path);
                    is_changed |= manifest.record(dir, touched, is_first)?;
                }
                Ok(manifest.record_truncated(&changes.unsaved) || is_changed)
            },
        )?;
        Ok(())
    }
}

/// Records what a command did to `path` while tools of the turn made the `moves`: each touch belongs
/// to the time between two of them. Returns whether that was possible.
fn place_touches(
    manifest: &mut TurnCheckpointManifest,
    dir: &Path,
    moves: Range<usize>,
    path: &str,
    origin: &Origin<'_>,
) -> Result<bool, HarnessError> {
    let records = &manifest.moves[moves.clone()];
    let place_of = |touch: &Touch| {
        let later = records
            .iter()
            .position(|record| touch.found_at < record.moved_at);
        later.map(|at| moves.start + at)
    };
    let mut places: Vec<(Option<usize>, &Touch, Option<StagedPreState>)> = Vec::new();
    for (touch, found) in origin.touches.iter().zip(&origin.found) {
        let place = place_of(touch);
        let is_first = places.last().is_none_or(|(last, ..)| *last != place);
        let pre_state = if is_first { pre_state_of(*found) } else { None };
        if is_first && pre_state.is_none() {
            return Ok(false);
        }
        places.push((place, touch, pre_state));
    }
    for (place, touch, pre_state) in places {
        let (files, touches) = match place {
            Some(at) => {
                let record = &mut manifest.moves[at];
                (&mut record.earlier, &mut record.earlier_touches)
            }
            None => (&mut manifest.files, &mut manifest.touches),
        };
        let is_first = add_touch(touches, path, touch.clone());
        if let Some(pre_state) = pre_state
            && (is_first || !files.contains_key(path))
        {
            files.insert(path.to_owned(), save_pre_state(dir, pre_state)?);
        }
    }
    Ok(true)
}

/// The state of a file before it is moved; folders have none.
pub(super) fn moved_state(sandbox: &WorkspaceSandbox, rel: &str) -> Option<EntryState> {
    (!is_real_dir(&sandbox.root().join(rel))).then(|| EntryState::at(sandbox.root(), rel))
}
