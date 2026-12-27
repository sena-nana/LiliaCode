//! The memories in the settings: loading them, the user's changes and their versions.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

use lilia_contracts::{
    MemoryContent, MemoryId, MemoryState, ProductError, ProductMemory, ProductRevision,
};
use lilia_harness::HarnessError;
use lilia_product::{
    CommandError, CommandOutcome, CommandValue, MemoryChange, MemoryMerge, MemoryPatch, NewMemory,
    ProductCommand, memory_pairs,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath, untrack};
use nana_ui_platform::WindowId;

use super::project_page::{Revised, SAVE_FAILED, user_command};
use super::tasks::{Policy, Task, TaskKey, TaskOutcome};
use super::{DOUBLE_CLICK, DesktopError, LiliaDesktopApp};
use crate::messages::{
    ChangeResult, DesktopMessage, MemoryChangeDone, MemoryMergeUndone, MemoryMsg,
    PendingConfirmAction,
};
use crate::store::{
    MERGE_CHANGED, MemoriesStoreStoreFields, MemoryDraft, MemoryFilter, MemoryHistory,
    MemoryMerged, MemoryMerging, MemoryOrigin, MemoryRow, MemoryTab, MemoryUse, NEW_MEMORY,
    SettingsSection, SettingsStoreStoreFields, ShellStoreStoreFields, Tidied, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, edit_memory, listed_memories, listed_tidying,
    memory_untracked, settle_memory, show_memory,
};
use crate::target_ids::{
    MEMORIES_NEW, MEMORY_MERGE_CONFIRM, MEMORY_TITLE, MEMORY_UNDO_MERGE, memory_row_target_id,
    memory_tab_target_id, memory_use_target_id, tidy_target_id,
};

/// How many versions are read at a time.
const VERSIONS: u32 = 20;
const GONE: &str = "这条记忆已被删除";
const MERGE_FAILED: &str = "没有合并成功，请再试一次";

type Context<'a> = Option<&'a RuntimeProgramContext<DesktopMessage>>;

/// All changes of memories go in one row.
pub(super) fn change_key() -> TaskKey {
    TaskKey::project("memories", "memories.change")
}

impl Revised for ProductMemory {
    const ENTITY: &'static str = "memory";

    fn key(&self) -> (&str, ProductRevision) {
        (self.id.as_str(), self.revision)
    }

    fn changed(outcome: &CommandOutcome) -> Option<&Self> {
        outcome.memory()
    }

    fn current(error: &CommandError) -> Option<&Self> {
        error.current_memory()
    }

    fn refusal(error: &CommandError) -> &'static str {
        match error {
            CommandError::Product(ProductError::NotFound { entity, .. }) if entity == "project" => {
                "这个项目已被删除，请另选范围"
            }
            CommandError::Product(ProductError::NotFound { entity, .. })
                if entity == "conversation" =>
            {
                "这个会话已被删除，请另选范围"
            }
            _ => SAVE_FAILED,
        }
    }
}

/// Whether what the user wants with `seen` means the same with `current`.
fn stands(change: &MemoryChange, seen: &ProductMemory, current: &ProductMemory) -> bool {
    let is_same_version = current.version == seen.version;
    let is_same_state = current.state == seen.state;
    match change {
        // What the user thinks of it does not depend on what it says now.
        MemoryChange::Edit(MemoryPatch {
            content: None,
            place: None,
            always: None,
            ..
        }) => true,
        MemoryChange::Edit(_) => {
            is_same_version
                && current.always == seen.always
                && (current.scope, &current.project_id, &current.conversation_id)
                    == (seen.scope, &seen.project_id, &seen.conversation_id)
        }
        MemoryChange::Restore { .. } => is_same_version,
        MemoryChange::SetState(_) => is_same_state,
        MemoryChange::KeepApart(_) | MemoryChange::KeepUnused => true,
        MemoryChange::Delete => is_same_version && is_same_state,
    }
}

fn put_memory(store: Store<WorkbenchStore>, memory: ProductMemory) {
    store.memories().all().update(|all| {
        match all.iter_mut().find(|one| one.id == memory.id) {
            Some(shown) if shown.revision < memory.revision => *shown = memory,
            Some(_) => {}
            None => all.push(memory),
        }
        sort(all);
    });
}

fn sort(all: &mut [ProductMemory]) {
    all.sort_by(|a, b| {
        let by_time = b.updated_at.cmp(&a.updated_at);
        by_time.then_with(|| a.id.as_str().cmp(b.id.as_str()))
    });
}

/// Forgets what could not be saved from the conversation once it is so anyway, or the memory
/// is gone.
fn forget_settled_failures(store: Store<WorkbenchStore>) {
    let failed = store.memories().failed_uses();
    let is_open = |id: &str, change: &MemoryChange| {
        memory_untracked(store, id).is_some_and(|memory| match change {
            MemoryChange::SetState(state) => memory.state != *state,
            MemoryChange::Edit(patch) => patch.feedback != Some(memory.feedback),
            _ => true,
        })
    };
    let mut open = failed.get_untracked();
    let before = open.len();
    open.retain(|id, change| is_open(id, change));
    if open.len() != before {
        failed.set(open);
    }
}

/// Leaves a memory that is neither stored nor edited.
fn close_if_gone(store: Store<WorkbenchStore>) {
    let memories = store.memories();
    let selected = memories.selected().get_untracked();
    if selected.is_empty() || memory_untracked(store, &selected).is_some() {
        return;
    }
    memories.history().set(None);
    let is_edited = |drafts: &BTreeMap<String, MemoryDraft>| drafts.contains_key(&selected);
    if !memories.drafts().with(is_edited) {
        memories.selected().set(String::new());
    }
}

/// Changes the versions that are shown, if they are those of `id`.
fn edit_history(store: Store<WorkbenchStore>, id: &str, edit: impl FnOnce(&mut MemoryHistory)) {
    let history = store.memories().history();
    if history.with(|history| history.as_ref().is_some_and(|history| history.id == id)) {
        history.update(|history| {
            if let Some(history) = history {
                edit(history);
            }
        });
    }
}

fn tidy_tab() -> String {
    memory_tab_target_id(&format!("{:?}", MemoryTab::Tidy))
}

/// Changes the merge of these two, wherever it is. Returns whether that is what the user sees.
fn edit_merge_of(
    store: Store<WorkbenchStore>,
    ids: &[String; 2],
    edit: impl FnOnce(&mut Option<MemoryMerging>),
) -> bool {
    let memories = store.memories();
    let is_current = |merging: &Option<MemoryMerging>| {
        let merging = merging.as_ref();
        merging.is_some_and(|merging| merging.is_of(ids))
    };
    if memories.merging().with(is_current) {
        memories.merging().update(edit);
        return memories.merging_open().get_untracked();
    }
    memories.merges_aside().update(|aside| {
        let at = aside.iter().position(|merging| merging.is_of(ids));
        let mut merging = at.map(|at| aside.remove(at));
        edit(&mut merging);
        aside.extend(merging);
    });
    false
}

/// Puts the merge that the user looked at aside, unless nothing would be lost without it.
fn set_merge_aside(store: Store<WorkbenchStore>) {
    let memories = store.memories();
    let merging = memories.merging().get_untracked();
    if let Some(merging) = merging.filter(MemoryMerging::is_needed) {
        memories.merges_aside().update(|aside| aside.push(merging));
    }
    memories.merging().set(None);
}

fn edit_merge(store: Store<WorkbenchStore>, edit: impl FnOnce(&mut MemoryMerging)) {
    store.memories().merging().update(|merging| {
        if let Some(merging) = merging {
            edit(merging);
        }
    });
}

/// Notes that the user decided on what has this key. Returns whether that was meant for it.
fn begin_tidying(store: Store<WorkbenchStore>, key: &str) -> bool {
    let tidied = store.memories().tidied();
    let is_double = |tidied: &Option<Tidied>| {
        let tidied = tidied.as_ref();
        tidied.is_some_and(|tidied| tidied.is_double(DOUBLE_CLICK))
    };
    if tidied.with(is_double) {
        return false;
    }
    let keys = untrack(|| listed_tidying(store)).keys();
    let at = keys.iter().position(|one| one == key);
    let next = at.and_then(|at| keys.get(at + 1).or_else(|| keys.get(at.checked_sub(1)?)));
    tidied.set(Some(Tidied {
        at: Instant::now(),
        is_waiting: true,
        next: next.cloned(),
    }));
    true
}

/// Opens the memory, or none, with the list on it.
fn show_in_list(store: Store<WorkbenchStore>, memory: Option<&ProductMemory>) {
    let memories = store.memories();
    let Some(memory) = memory else {
        show_memory(store, String::new());
        return;
    };
    let key = memory.id.as_str();
    memories.tab().set(MemoryTab::of(memory.state));
    let is_listed = |rows: Vec<MemoryRow>| rows.iter().any(|row| row.key == key);
    if !is_listed(untrack(|| listed_memories(store))) {
        memories.search().set(String::new());
        memories.filter().set(MemoryFilter::default());
    }
    show_memory(store, key.to_owned());
}

fn is_in_view(store: Store<WorkbenchStore>) -> bool {
    store.shell().active_tab().get_untracked() == WorkbenchTab::Settings
        && store.settings().active_settings_section().get_untracked() == SettingsSection::Memory
}

impl LiliaDesktopApp {
    pub(super) fn handle_memory_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        message: MemoryMsg,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let memories = store.memories();
        match message {
            MemoryMsg::Changed => self.refresh_memories(window_id, cx, context)?,
            MemoryMsg::Load => self.load_memories(window_id, cx, context)?,
            MemoryMsg::Loaded(read) => {
                memories.read_failed().set(read.is_none());
                if let Some(read) = read {
                    show_loaded(store, read);
                    self.follow_memory(window_id, cx, context, store)?;
                    self.follow_merge(store);
                    self.find_memory_pairs(window_id, cx, context, store)?;
                }
            }
            MemoryMsg::Open(key) => {
                show_memory(store, key);
                self.follow_memory(window_id, cx, context, store)?;
            }
            MemoryMsg::OpenNew => {
                memories.drafts().update(|drafts| {
                    drafts
                        .entry(NEW_MEMORY.to_owned())
                        .or_insert_with(MemoryDraft::blank);
                });
                show_memory(store, NEW_MEMORY.to_owned());
            }
            MemoryMsg::CancelNew => {
                let is_edited = memories.drafts().with(|drafts| {
                    let draft = drafts.get(NEW_MEMORY);
                    draft.is_some_and(|draft| draft.sent.is_none() && draft.is_edited())
                });
                if is_edited {
                    let action = PendingConfirmAction::DropNewMemory;
                    self.request_confirm(window_id, cx, action)?;
                } else {
                    self.drop_memory_draft(window_id, cx, NEW_MEMORY)?;
                }
            }
            MemoryMsg::Close => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                let row = memory_row_target_id(&memories.selected().get_untracked());
                show_memory(store, String::new());
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[&row, MEMORIES_NEW])?;
                }
            }
            MemoryMsg::Save(key) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                self.save_memory(window_id, cx, context, store, &key)?;
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[MEMORY_TITLE])?;
                }
            }
            MemoryMsg::Created(result) => {
                match result {
                    Ok(memory) => {
                        if self.show_created_memory(store, *memory) {
                            self.go_on_at(window_id, cx, &[MEMORY_TITLE])?;
                            self.follow_memory(window_id, cx, context, store)?;
                        }
                    }
                    Err(reason) => edit_memory(store, NEW_MEMORY, |draft| {
                        draft.sent = None;
                        draft.failed = Some(reason);
                    }),
                }
                self.load_memories(window_id, cx, context)?;
            }
            MemoryMsg::KeepEdits(id) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                if let Some(current) = memory_untracked(store, &id) {
                    edit_memory(store, &id, |draft| draft.rebase(&current));
                }
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[MEMORY_TITLE])?;
                }
            }
            MemoryMsg::DropEdits(key) => self.drop_memory_draft(window_id, cx, &key)?,
            MemoryMsg::SetState { id, state } => {
                let change = MemoryChange::SetState(state);
                self.change_memory(window_id, cx, context, &id, change)?;
            }
            MemoryMsg::Delete(id) => {
                if let Some(seen) = memory_untracked(store, &id) {
                    let lost = memories.drafts().with(|drafts| {
                        let draft = drafts.get(&id).filter(|draft| draft.sent.is_none());
                        draft.map(MemoryDraft::unsaved_text)
                    });
                    let message = format!(
                        "所有版本都会删除，无法恢复。以前的会话中仍会保留用过的内容。{}",
                        lost.unwrap_or_default()
                    );
                    let seen = Box::new(seen);
                    let action = PendingConfirmAction::DeleteMemory { seen, message };
                    self.request_confirm(window_id, cx, action)?;
                }
            }
            MemoryMsg::ChangeDone(done) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                self.show_memory_change(window_id, cx, store, *done)?;
                if by_keyboard {
                    self.go_on_tidying(window_id, cx, store)?;
                }
                self.follow_memory(window_id, cx, context, store)?;
                self.load_memories(window_id, cx, context)?;
            }
            MemoryMsg::OriginRead(origin) => {
                if memories.selected().get_untracked() == origin.id {
                    memories.origin().set(Some(*origin));
                }
            }
            MemoryMsg::OpenHistory(id) => {
                let Some(current) = memory_untracked(store, &id) else {
                    return Ok(());
                };
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                let history = MemoryHistory::of(id, current.version, by_keyboard);
                memories.history().set(Some(history));
                self.read_memory_versions(window_id, cx, context, store, None)?;
            }
            MemoryMsg::CloseHistory => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                memories.history_button_takes_focus().set(by_keyboard);
                memories.history().set(None);
            }
            MemoryMsg::ReadVersions => {
                let history = memories.history();
                let next = history.with(|history| history.as_ref()?.next_to_read());
                if let Some(before) = next {
                    self.read_memory_versions(window_id, cx, context, store, before)?;
                }
            }
            MemoryMsg::VersionsRead { id, before, read } => {
                let read = read.map(|read| (read.items, read.has_older));
                edit_history(store, &id, |history| history.take_in(before, read));
            }
            MemoryMsg::Restore(id) => {
                let chosen = memories.history().with(|history| {
                    let history = history.as_ref().filter(|history| history.id == id)?;
                    history.to_restore(DOUBLE_CLICK)
                });
                if let Some(version) = chosen {
                    let by_keyboard = self.moves_by_keyboard(window_id, cx);
                    edit_history(store, &id, |history| history.begin_restoring(by_keyboard));
                    let change = MemoryChange::Restore { version };
                    self.change_memory(window_id, cx, context, &id, change)?;
                }
            }
            MemoryMsg::PairsFound(found) => {
                if found.is_some() {
                    memories.pairs().set(found);
                }
            }
            MemoryMsg::Tidy { key, id, change } => {
                if begin_tidying(store, &key) {
                    self.change_memory(window_id, cx, context, &id, change)?;
                }
            }
            MemoryMsg::OpenMerge(ids) => {
                let is_current = memories.merging().with(|merging| {
                    let merging = merging.as_ref();
                    merging.is_some_and(|merging| merging.is_of(&ids))
                });
                if !is_current {
                    let mut wanted = None;
                    edit_merge_of(store, &ids, |merging| wanted = merging.take());
                    if wanted.is_none() {
                        let pair = ids.map(|id| memory_untracked(store, &id));
                        if let [Some(first), Some(second)] = pair {
                            wanted = Some(MemoryMerging::new([first, second]));
                        }
                    }
                    let Some(wanted) = wanted else {
                        return Ok(());
                    };
                    set_merge_aside(store);
                    memories.merging().set(Some(wanted));
                }
                memories.merging_open().set(true);
            }
            MemoryMsg::KeepOfMerge(kept) => edit_merge(store, |merging| {
                if !merging.sent {
                    merging.keep(kept);
                }
            }),
            MemoryMsg::HideMerge => memories.merging_open().set(false),
            MemoryMsg::CancelMerge => {
                memories.merging_open().set(false);
                memories.merging().update(|merging| {
                    if merging.as_ref().is_some_and(|merging| !merging.sent) {
                        *merging = None;
                    }
                });
            }
            MemoryMsg::Merge => self.merge_memories(window_id, cx, context, store)?,
            MemoryMsg::Merged { ids, result } => {
                let mut by_keyboard = false;
                let is_seen = match result {
                    Ok(kept) => {
                        let mut done = None;
                        let is_seen = edit_merge_of(store, &ids, |merging| done = merging.take());
                        by_keyboard = done.is_some_and(|done| done.by_keyboard);
                        self.show_merged(store, &ids, *kept, is_seen);
                        is_seen
                    }
                    Err(reason) => {
                        let is_seen = edit_merge_of(store, &ids, |merging| {
                            if let Some(merging) = merging {
                                by_keyboard = merging.by_keyboard;
                                merging.sent = false;
                                merging.notice = Some(reason.clone());
                            }
                        });
                        if !is_seen {
                            self.show_toast(store, "error", reason);
                        }
                        is_seen
                    }
                };
                self.load_memories(window_id, cx, context)?;
                if by_keyboard && is_seen {
                    self.go_on_at(window_id, cx, &[MEMORY_UNDO_MERGE, MEMORY_MERGE_CONFIRM])?;
                }
            }
            MemoryMsg::UndoMerge => self.undo_memory_merge(window_id, cx, context, store)?,
            MemoryMsg::MergeUndone(result) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                if matches!(result, MemoryMergeUndone::Failed) {
                    memories.merged().update(|merged| {
                        if let Some(merged) = merged {
                            merged.undoing = false;
                        }
                    });
                } else {
                    memories.merged().set(None);
                }
                let (tone, text) = match result {
                    MemoryMergeUndone::Done {
                        content_restored: true,
                    } => ("success", "已撤销合并"),
                    MemoryMergeUndone::Done { .. } => {
                        ("info", "另一条已恢复。这条之后有新的修改，内容没有改回")
                    }
                    MemoryMergeUndone::TooLate => ("error", "这次合并已不能撤销"),
                    MemoryMergeUndone::Failed => ("error", "没有撤销成功，请再试一次"),
                };
                self.show_toast(store, tone, text);
                self.load_memories(window_id, cx, context)?;
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[&tidy_tab()])?;
                }
            }
            MemoryMsg::ToggleUses(turn) => {
                let mut is_open = false;
                memories.open_uses().update(|open| {
                    is_open = !open.remove(&turn);
                    if is_open {
                        open.insert(turn);
                    }
                });
                if is_open && !memories.loaded().get_untracked() {
                    self.load_memories(window_id, cx, context)?;
                }
            }
            MemoryMsg::ToggleUsedText(place) => memories.shown_texts().update(|shown| {
                if !shown.remove(&place) {
                    shown.insert(place);
                }
            }),
            MemoryMsg::ViewUsed(id) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                self.select_settings_section(window_id, cx, SettingsSection::Memory)?;
                let known = id.and_then(|id| memory_untracked(store, &id));
                show_in_list(store, known.as_ref());
                self.follow_memory(window_id, cx, context, store)?;
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[MEMORY_TITLE, MEMORIES_NEW])?;
                }
            }
            MemoryMsg::ChangeUsed(place, change) => {
                self.change_used_memory(window_id, cx, context, store, place, change)?;
            }
            MemoryMsg::ChangeUsedAgain(place) => {
                let failed = memories.failed_uses();
                if let Some(change) = failed.with(|failed| failed.get(&place.id).cloned()) {
                    self.change_used_memory(window_id, cx, context, store, place, change)?;
                }
            }
            MemoryMsg::UsedChanged {
                place,
                change,
                result,
            } => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                self.show_used_memory_change(store, &place.id, change, result);
                if by_keyboard {
                    let next = ["undo", "menu", "text"];
                    let next = next.map(|action| memory_use_target_id(action, &place));
                    self.go_on_at(window_id, cx, &next.each_ref().map(String::as_str))?;
                }
                self.load_memories(window_id, cx, context)?;
            }
        }
        forget_settled_failures(store);
        cx.flush_reactive()?;
        Ok(())
    }

    /// Compares the memories, which takes a while if there are many.
    fn find_memory_pairs(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let all = store.memories().all().get_untracked();
        let key = TaskKey::window(window_id, "memories.pairs");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |token| {
            let found = memory_pairs(&all, || token.is_cancelled());
            TaskOutcome::done(MemoryMsg::PairsFound(found))
        });
        self.run_task(cx, context, work)
    }

    /// The focus goes from what was decided on to what comes next.
    fn go_on_tidying(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let memories = store.memories();
        let tidied = memories.tidied().get_untracked();
        let is_tidying = memories.tab().get_untracked() == MemoryTab::Tidy;
        let Some(tidied) = tidied.filter(|tidied| tidied.is_waiting && is_tidying) else {
            return Ok(());
        };
        memories.tidied().update(|tidied| {
            if let Some(tidied) = tidied {
                tidied.is_waiting = false;
            }
        });
        let next = tidied.next.map(|key| tidy_target_id(&key, "keep"));
        let tab = tidy_tab();
        self.go_on_at(window_id, cx, &[next.as_deref().unwrap_or(&tab), &tab])
    }

    /// What the user is about to merge may have changed or be gone. What the user wrote stays.
    fn follow_merge(&mut self, store: Store<WorkbenchStore>) {
        let memories = store.memories();
        let all = memories.all().get_untracked();
        // Whether it is still worth anything.
        let follow = |merging: &mut MemoryMerging| {
            merging.sent || merging.follow(&all) || merging.is_edited()
        };
        let mut aside = memories.merges_aside().get_untracked();
        aside.retain_mut(|merging| follow(merging) && merging.is_needed());
        memories.merges_aside().set(aside);
        let Some(mut merging) = memories.merging().get_untracked() else {
            return;
        };
        if follow(&mut merging) {
            memories.merging().set(Some(merging));
            return;
        }
        memories.merging().set(None);
        if memories.merging_open().get_untracked() {
            memories.merging_open().set(false);
            self.show_toast(store, "error", "要合并的记忆已在别处变化，没有合并");
        }
    }

    fn merge_memories(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let merging = store.memories().merging().get_untracked();
        let Some(merging) =
            merging.filter(|merging| merging.can_merge() && merging.was_seen(DOUBLE_CLICK))
        else {
            return Ok(());
        };
        // The button that has the focus is about to lose it.
        let by_keyboard = self.moves_by_keyboard(window_id, cx);
        edit_merge(store, |merging| {
            merging.sent = true;
            merging.by_keyboard = by_keyboard;
            merging.notice = None;
        });
        let ids = merging.ids();
        let kept = merging.pair[merging.kept].clone();
        let other = &merging.pair[1 - merging.kept];
        let command = ProductCommand::MergeMemories(MemoryMerge {
            keep: kept.id,
            content: MemoryContent {
                text: merging.text,
                ..kept.content
            },
            others: vec![(other.id.clone(), other.revision.into())],
        });
        let service = Arc::clone(self.harness_read().product_service());
        let work = Task::new(window_id, change_key(), Policy::Queue, move |_| {
            let merged = user_command()
                .map_err(CommandError::from)
                .and_then(|mut meta| {
                    meta.expected_revision = Some(kept.revision.into());
                    service.execute(&meta, &command)
                });
            let result = match merged {
                Ok(outcome) => {
                    let kept = outcome.memory().cloned().map(Box::new);
                    kept.ok_or_else(|| MERGE_FAILED.into())
                }
                Err(error) if error.current_memory().is_some() => Err(MERGE_CHANGED.into()),
                Err(_) => Err(MERGE_FAILED.into()),
            };
            TaskOutcome::done(MemoryMsg::Merged { ids, result })
        });
        self.run_change(cx, context, window_id, work, |_, _| {})
    }

    /// `is_seen`: whether its dialog is open.
    fn show_merged(
        &mut self,
        store: Store<WorkbenchStore>,
        ids: &[String; 2],
        kept: ProductMemory,
        is_seen: bool,
    ) {
        let memories = store.memories();
        memories.merged().set(Some(MemoryMerged {
            kept: kept.id.as_str().to_owned(),
            version: kept.version,
            undoing: false,
        }));
        memories.all().update(|all| {
            let gone = all
                .iter_mut()
                .find(|one| one.id != kept.id && ids.iter().any(|id| one.id.as_str() == id));
            if let Some(gone) = gone {
                gone.state = MemoryState::Archived;
            }
        });
        put_memory(store, kept);
        if is_seen {
            memories.merging_open().set(false);
        }
        if !is_in_view(store) {
            self.show_toast(store, "success", "已合并，另一条已归档");
        }
    }

    fn undo_memory_merge(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let merged = store.memories().merged();
        let Some(undone) = merged.get_untracked().filter(|merged| !merged.undoing) else {
            return Ok(());
        };
        merged.set(Some(MemoryMerged {
            undoing: true,
            ..undone.clone()
        }));
        let command = ProductCommand::UndoMemoryMerge {
            id: MemoryId::new(undone.kept).map_err(HarnessError::from)?,
            version: undone.version,
        };
        let service = Arc::clone(self.harness_read().product_service());
        let work = Task::new(window_id, change_key(), Policy::Queue, move |_| {
            let result = user_command()
                .map_err(CommandError::from)
                .and_then(|meta| service.execute(&meta, &command));
            TaskOutcome::done(MemoryMsg::MergeUndone(match result {
                Ok(outcome) => MemoryMergeUndone::Done {
                    content_restored: matches!(
                        outcome.value,
                        CommandValue::MergeUndone {
                            content_restored: true,
                            ..
                        }
                    ),
                },
                Err(CommandError::Product(
                    ProductError::InvalidState { .. } | ProductError::NotFound { .. },
                )) => MemoryMergeUndone::TooLate,
                Err(_) => MemoryMergeUndone::Failed,
            }))
        });
        self.run_change(cx, context, window_id, work, |_, _| {})
    }

    /// Reads the memories anew if the window shows them or tried to.
    pub(super) fn refresh_memories(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let memories = store.memories();
        if memories.loaded().get_untracked() || memories.read_failed().get_untracked() {
            self.load_memories(window_id, cx, context)?;
        }
        Ok(())
    }

    pub(super) fn load_memories(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
    ) -> Result<(), DesktopError> {
        let service = Arc::clone(self.harness_read().product_service());
        let key = TaskKey::window(window_id, "memories.load");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            TaskOutcome::done(MemoryMsg::Loaded(service.memories().ok()))
        });
        self.run_task(cx, context, work)
    }

    /// Lets the detail and the versions that are shown follow the selected memory.
    fn follow_memory(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let memories = store.memories();
        let Some(current) = memory_untracked(store, &memories.selected().get_untracked()) else {
            return Ok(());
        };
        let id = current.id.as_str().to_owned();
        let known = memories.origin().with(|origin| {
            let origin = origin.as_ref().filter(|origin| origin.id == id)?;
            Some(origin.current.number)
        });
        if known != Some(current.version) {
            let service = Arc::clone(self.harness_read().product_service());
            let key = TaskKey::window(window_id, "memories.origin");
            let memory = current.id.clone();
            let id = id.clone();
            let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
                let read = || {
                    let first = service.memory_version(&memory, 1).ok()??;
                    let newest = service.memory_versions(&memory, None, 1).ok()?;
                    Some(MemoryOrigin {
                        id,
                        current: newest.items.into_iter().next()?,
                        conversation: first.conversation_id,
                    })
                };
                match read() {
                    Some(origin) => TaskOutcome::done(MemoryMsg::OriginRead(Box::new(origin))),
                    None => TaskOutcome::default(),
                }
            });
            self.run_task(cx, context, work)?;
        }
        let mut is_newer = false;
        edit_history(store, &id, |history| {
            is_newer = history.follow(current.version);
        });
        if is_newer {
            self.read_memory_versions(window_id, cx, context, store, None)?;
        }
        Ok(())
    }

    fn read_memory_versions(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        store: Store<WorkbenchStore>,
        before: Option<u32>,
    ) -> Result<(), DesktopError> {
        let history = store.memories().history();
        let id = history.with(|history| history.as_ref().map(|history| history.id.clone()));
        let Some(id) = id else {
            return Ok(());
        };
        edit_history(store, &id, |history| {
            history.reading = true;
            history.read_failed = false;
        });
        let memory = MemoryId::new(id.as_str()).map_err(HarnessError::from)?;
        let service = Arc::clone(self.harness_read().product_service());
        let key = TaskKey::window(window_id, "memories.versions");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let read = service.memory_versions(&memory, before, VERSIONS).ok();
            TaskOutcome::done(MemoryMsg::VersionsRead { id, before, read })
        });
        self.run_task(cx, context, work)
    }

    /// Forgets what the user entered, unless it is on its way to be saved.
    pub(super) fn drop_memory_draft(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        key: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let by_keyboard = self.moves_by_keyboard(window_id, cx);
        store.memories().drafts().update(|drafts| {
            if drafts.get(key).is_some_and(|draft| draft.sent.is_none()) {
                drafts.remove(key);
            }
        });
        close_if_gone(store);
        if by_keyboard {
            self.go_on_at(window_id, cx, &[MEMORY_TITLE, MEMORIES_NEW])?;
        }
        Ok(())
    }

    fn save_memory(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        store: Store<WorkbenchStore>,
        key: &str,
    ) -> Result<(), DesktopError> {
        let drafts = store.memories().drafts();
        let Some(draft) = drafts.with(|drafts| drafts.get(key).cloned()) else {
            return Ok(());
        };
        if !draft.can_save(memory_untracked(store, key).as_ref()) {
            return Ok(());
        }
        edit_memory(store, key, |draft| {
            draft.sent = Some(draft.form.clone());
            draft.failed = None;
        });
        let patch = draft.patch();
        if let Some(base) = draft.base {
            let change = MemoryChange::Edit(patch);
            return self.run_memory_change(window_id, cx, context, base, change);
        }
        let Some(place) = draft.form.place else {
            return Ok(());
        };
        let new = NewMemory {
            place,
            content: draft.form.content,
            always: draft.form.always,
            source: None,
            is_extracted: false,
        };
        let service = Arc::clone(self.harness_read().product_service());
        let work = Task::new(window_id, change_key(), Policy::Queue, move |_| {
            let created = user_command()
                .map_err(CommandError::from)
                .and_then(|meta| service.execute(&meta, &ProductCommand::CreateMemory(new)));
            TaskOutcome::done(MemoryMsg::Created(match created {
                Ok(outcome) => {
                    let memory = outcome.memory().cloned().map(Box::new);
                    memory.ok_or_else(|| SAVE_FAILED.into())
                }
                Err(error) => Err(ProductMemory::refusal(&error).into()),
            }))
        });
        self.run_change(cx, context, window_id, work, |_, _| {})
    }

    /// Changes the memory as the window shows it.
    fn change_memory(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        id: &str,
        change: MemoryChange,
    ) -> Result<(), DesktopError> {
        let store = self.windows.get(&window_id).map(|session| session.store);
        match store.and_then(|store| memory_untracked(store, id)) {
            Some(seen) => self.run_memory_change(window_id, cx, context, seen, change),
            None => Ok(()),
        }
    }

    pub(super) fn run_memory_change(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        seen: ProductMemory,
        change: MemoryChange,
    ) -> Result<(), DesktopError> {
        let service = Arc::clone(self.harness_read().product_service());
        let log = self.project_page.own.clone();
        let work = Task::new(window_id, change_key(), Policy::Queue, move |_| {
            let id = seen.id.clone();
            let command = ProductCommand::ChangeMemory {
                id: id.clone(),
                change: change.clone(),
            };
            let result = log.apply_to(window_id, &service, seen, &command, |seen, current| {
                stands(&change, seen, current)
            });
            TaskOutcome::done(MemoryMsg::ChangeDone(Box::new(MemoryChangeDone {
                id: id.into_inner(),
                change,
                result,
            })))
        });
        self.run_change(cx, context, window_id, work, |_, _| {})
    }

    /// Changes a memory from the conversation, where a draft in the settings does not matter.
    fn change_used_memory(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Context<'_>,
        store: Store<WorkbenchStore>,
        place: MemoryUse,
        change: MemoryChange,
    ) -> Result<(), DesktopError> {
        let Some(seen) = memory_untracked(store, &place.id) else {
            return Ok(());
        };
        let service = Arc::clone(self.harness_read().product_service());
        let log = self.project_page.own.clone();
        let work = Task::new(window_id, change_key(), Policy::Queue, move |_| {
            let command = ProductCommand::ChangeMemory {
                id: seen.id.clone(),
                change: change.clone(),
            };
            let result = log.apply_to(window_id, &service, seen, &command, |seen, current| {
                stands(&change, seen, current)
            });
            TaskOutcome::done(MemoryMsg::UsedChanged {
                place,
                change,
                result,
            })
        });
        self.run_change(cx, context, window_id, work, |_, _| {})
    }

    fn show_used_memory_change(
        &mut self,
        store: Store<WorkbenchStore>,
        id: &str,
        change: MemoryChange,
        result: ChangeResult<ProductMemory>,
    ) {
        let memories = store.memories();
        let is_refused = matches!(result, ChangeResult::Refused(_));
        match result {
            ChangeResult::Saved(memory) | ChangeResult::Late(memory) => {
                put_memory(store, *memory);
                settle_memory(store, id);
            }
            ChangeResult::Deleted => {
                memories
                    .all()
                    .update(|all| all.retain(|one| one.id.as_str() != id));
                close_if_gone(store);
            }
            ChangeResult::Refused(_) => {}
        }
        memories.failed_uses().update(|failed| {
            if is_refused {
                failed.insert(id.to_owned(), change);
            } else {
                failed.remove(id);
            }
        });
    }

    /// Whether the user sees it now.
    fn show_created_memory(&mut self, store: Store<WorkbenchStore>, memory: ProductMemory) -> bool {
        let memories = store.memories();
        let id = memory.id.as_str().to_owned();
        put_memory(store, memory.clone());
        memories.drafts().update(|drafts| {
            if let Some(mut draft) = drafts.remove(NEW_MEMORY) {
                draft.after_save(&memory);
                if draft.is_edited() {
                    drafts.insert(id.clone(), draft);
                }
            }
        });
        let was_open = memories.selected().get_untracked() == NEW_MEMORY;
        if was_open {
            show_memory(store, id);
        }
        if !(was_open && is_in_view(store)) {
            // The user went on to something else meanwhile.
            let told = format!("已新增记忆“{}”", memory.content.title);
            self.show_toast(store, "success", told);
        }
        was_open
    }

    fn show_memory_change(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        done: MemoryChangeDone,
    ) -> Result<(), DesktopError> {
        let memories = store.memories();
        let id = done.id.as_str();
        // The user may have left the versions meanwhile.
        let is_restoring = memories.history().with(|history| {
            let history = history.as_ref().filter(|history| history.id == id);
            history.is_some_and(|history| history.restoring)
        });
        let has_draft = || memories.drafts().with(|drafts| drafts.contains_key(id));
        match (done.result, done.change) {
            (ChangeResult::Saved(memory), change) => {
                put_memory(store, (*memory).clone());
                match change {
                    MemoryChange::Restore { .. } => {
                        if has_draft() {
                            edit_memory(store, id, |draft| {
                                if draft.sent.is_none() {
                                    draft.rebase(&memory);
                                }
                            });
                        }
                        edit_history(store, id, |history| {
                            history.restoring = false;
                            history.compare_with(memory.version);
                        });
                        if has_draft() {
                            self.show_toast(store, "info", "已恢复，你没保存的修改还在");
                        }
                    }
                    MemoryChange::Edit(_) => {
                        edit_memory(store, id, |draft| draft.after_save(&memory));
                    }
                    _ => settle_memory(store, id),
                }
            }
            (ChangeResult::Deleted, change) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                memories
                    .all()
                    .update(|all| all.retain(|one| one.id.as_str() != id));
                if matches!(change, MemoryChange::Delete) {
                    memories.drafts().update(|drafts| {
                        drafts.remove(id);
                    });
                    self.show_toast(store, "success", "已删除记忆");
                } else {
                    if has_draft() {
                        edit_memory(store, id, |draft| draft.sent = None);
                    }
                    self.show_toast(store, "error", GONE);
                }
                close_if_gone(store);
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[MEMORY_TITLE, MEMORIES_NEW])?;
                }
            }
            (ChangeResult::Late(current), change) => {
                let title = current.content.title.clone();
                put_memory(store, *current);
                match change {
                    MemoryChange::Restore { .. } if is_restoring => {
                        edit_history(store, id, |history| history.restoring = false);
                    }
                    MemoryChange::Restore { .. } => {
                        let told = format!("“{title}”刚有新的修改，没有恢复旧版本");
                        self.show_toast(store, "error", told);
                    }
                    MemoryChange::Edit(_) => {
                        edit_memory(store, id, |draft| draft.sent = None);
                        settle_memory(store, id);
                    }
                    _ => self.show_toast(store, "error", "这条记忆刚在别处被修改，请再看一次"),
                }
            }
            (ChangeResult::Refused(reason), change) => match change {
                MemoryChange::Restore { .. } if is_restoring => {
                    edit_history(store, id, |history| {
                        history.restoring = false;
                        history.restore_failed = true;
                    });
                }
                MemoryChange::Edit(_) => {
                    edit_memory(store, id, |draft| {
                        draft.sent = None;
                        draft.failed = Some(reason);
                    });
                    settle_memory(store, id);
                }
                _ => self.show_toast(store, "error", reason),
            },
        }
        Ok(())
    }
}

/// Keeps what is newer than the read, and what the user entered.
fn show_loaded(store: Store<WorkbenchStore>, mut read: Vec<ProductMemory>) {
    let memories = store.memories();
    memories.all().with(|shown| {
        let shown: HashMap<_, _> = shown.iter().map(|one| (one.id.as_str(), one)).collect();
        for one in &mut read {
            let newer = shown.get(one.id.as_str());
            if let Some(newer) = newer.filter(|other| other.revision > one.revision) {
                *one = (*newer).clone();
            }
        }
    });
    sort(&mut read);
    if memories.all().with(|shown| *shown != read) {
        memories.all().set(read);
    }
    memories.loaded().set(true);
    let edited: Vec<String> = memories
        .drafts()
        .with(|drafts| drafts.keys().cloned().collect());
    for id in edited {
        settle_memory(store, &id);
    }
    close_if_gone(store);
}
