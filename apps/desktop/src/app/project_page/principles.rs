//! The user's changes of design principles, and their versions.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use lilia_contracts::{AssetVersion, ProjectAsset};
use lilia_product::{AssetChange, NewAsset};

use super::*;
use crate::app::DOUBLE_CLICK;
use crate::messages::{PrincipleChangeDone, PrincipleChangeResult, PrincipleMsg};
use crate::store::{
    PrincipleDraft, PrincipleHistory, edit_principle, home_of_principles, new_principle_key,
    principle_untracked, project_of_new, project_view, says_the_same, settle_principle,
};

use crate::target_ids::{
    PRINCIPLE_TITLE, PRINCIPLES_NEW, is_node_visible_in_world, principle_row_target_id,
};

const GONE: &str = "这条原则已被删除";
const MOVED_ON: &str = "这条原则刚有新的修改，请再看一次";
/// How many versions are read at a time.
const VERSIONS: u32 = 20;

impl OwnLog {
    fn apply_to_principle(
        &self,
        window: WindowId,
        service: &ProductService,
        mut seen: ProjectAsset,
        change: &AssetChange,
    ) -> PrincipleChangeResult {
        let mut tries = 0;
        loop {
            tries += 1;
            let command = ProductCommand::ChangeAsset {
                id: seen.id.clone(),
                change: change.clone(),
            };
            let ran = self.run_on(window, service, seen.id.as_str(), seen.revision, &command);
            let error = match ran {
                Ok(outcome) => {
                    let saved = outcome.asset().cloned().map(Box::new);
                    return saved
                        .map_or(PrincipleChangeResult::Deleted, PrincipleChangeResult::Saved);
                }
                Err(error) => error,
            };
            let Some(current) = error.current_asset() else {
                return match error {
                    CommandError::Product(ProductError::NotFound { entity, .. })
                        if entity == "project_asset" =>
                    {
                        PrincipleChangeResult::Deleted
                    }
                    _ => PrincipleChangeResult::Refused(SAVE_FAILED.into()),
                };
            };
            let stands = match change {
                AssetChange::Restore { .. } => current.current.number == seen.current.number,
                _ => says_the_same(&seen, current),
            };
            if !stands || tries == ADDING_TRIES {
                return PrincipleChangeResult::Late(Box::new(current.clone()));
            }
            seen = current.clone();
        }
    }
}

pub(super) fn choosing_refusal(error: &ProductError, archived: bool) -> String {
    match error {
        ProductError::NotFound { entity, .. } if entity == "project_asset" => GONE.into(),
        ProductError::InvalidState { .. } if !archived => "这条原则已停用，请先启用".into(),
        error => refusal(error, archived),
    }
}

/// Keeps what is newer than the read or could not be read, and what the user entered.
pub(super) fn show_loaded_principles(store: Store<WorkbenchStore>, loaded: &mut TasksLoaded) {
    let principles = store.project_page().principles();
    let shown = principles.all().get_untracked();
    for one in &mut loaded.principles {
        if let Some(newer) = shown
            .iter()
            .find(|other| other.id == one.id && other.revision > one.revision)
        {
            *one = newer.clone();
        }
    }
    let failed = std::mem::take(&mut loaded.failed_principles);
    let read: BTreeSet<_> = loaded.principles.iter().map(|one| one.id.clone()).collect();
    let default = lilia_contracts::default_workspace_project_id();
    let kept = shown.into_iter().filter(|one| {
        let project = one.project_id.as_str();
        let is_moved = !loaded.projects.contains(project);
        let project = if is_moved { default.as_str() } else { project };
        failed.contains(project) && !read.contains(&one.id)
    });
    loaded.principles.extend(kept);
    principles.all().set(std::mem::take(&mut loaded.principles));
    principles.failed_projects().set(failed);

    let deleted = principles.drafts().with(|drafts| {
        let projects = drafts.iter().filter_map(|(key, draft)| draft.project(key));
        let deleted = projects.filter(|project| !loaded.projects.contains(*project));
        deleted.map(String::from).collect()
    });
    principles.deleted_projects().set(deleted);
    let edited: Vec<String> = principles
        .drafts()
        .with(|drafts| drafts.keys().cloned().collect());
    for id in edited {
        settle_principle(store, &id);
    }
    close_if_gone(store);
}

/// Leaves a principle that is neither stored nor edited.
fn close_if_gone(store: Store<WorkbenchStore>) {
    let principles = store.project_page().principles();
    let selected = principles.selected().get_untracked();
    if selected.is_empty() || principle_untracked(store, &selected).is_some() {
        return;
    }
    principles.history().set(None);
    if !principles
        .drafts()
        .with(|drafts| drafts.contains_key(&selected))
    {
        principles.selected().set(String::new());
    }
}

fn put_principle(store: Store<WorkbenchStore>, asset: ProjectAsset) {
    let all = store.project_page().principles().all();
    all.update(|all| match all.iter_mut().find(|one| one.id == asset.id) {
        Some(shown) if shown.revision < asset.revision => *shown = asset,
        Some(_) => {}
        None => all.push(asset),
    });
}

/// Changes the versions that are shown, if they are those of `id`.
fn edit_history(store: Store<WorkbenchStore>, id: &str, edit: impl FnOnce(&mut PrincipleHistory)) {
    let history = store.project_page().principles().history();
    if history.with(|history| history.as_ref().is_some_and(|history| history.id == id)) {
        history.update(|history| {
            if let Some(history) = history {
                edit(history);
            }
        });
    }
}

/// The user's own change made `asset` the current version.
fn compare_with(history: &mut PrincipleHistory, asset: &ProjectAsset) {
    history.compared_with = asset.current.number;
    history.chosen = None;
    history.moved_on = None;
    history.takes_focus = history.by_keyboard;
}

impl LiliaDesktopApp {
    pub(super) fn handle_principle_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        message: PrincipleMsg,
    ) -> Result<(), DesktopError> {
        let page = store.project_page();
        let principles = page.principles();
        match message {
            PrincipleMsg::OpenNew => {
                let key = new_principle_key(&page.project_id().get_untracked());
                principles.drafts().update(|drafts| {
                    drafts
                        .entry(key.clone())
                        .or_insert_with(PrincipleDraft::blank);
                });
                show_principle(store, key);
            }
            PrincipleMsg::CancelNew(key) => {
                let draft = principles.drafts().with(|drafts| drafts.get(&key).cloned());
                if draft.is_some_and(|draft| draft.sent.is_none() && draft.is_edited()) {
                    let action = PendingConfirmAction::DropNewPrinciple(key);
                    self.request_confirm(window_id, cx, action)?;
                } else {
                    self.drop_principle_draft(window_id, cx, &key)?;
                }
            }
            PrincipleMsg::Close => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                let row = principle_row_target_id(&principles.selected().get_untracked());
                show_principle(store, String::new());
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[&row, PRINCIPLES_NEW])?;
                }
            }
            PrincipleMsg::Save(key) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                self.save_principle(window_id, cx, context, store, &key)?;
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[PRINCIPLE_TITLE])?;
                }
            }
            PrincipleMsg::Created { key, result } => {
                match result {
                    Ok(asset) => {
                        if self.show_created_principle(store, &key, *asset) {
                            self.go_on_at(window_id, cx, &[PRINCIPLE_TITLE])?;
                        }
                    }
                    Err(reason) => edit_principle(store, &key, |draft| {
                        draft.sent = None;
                        draft.failed = Some(reason);
                    }),
                }
                self.load_tasks(window_id, cx, context)?;
            }
            PrincipleMsg::KeepEdits(id) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                if let Some(current) = principle_untracked(store, &id) {
                    edit_principle(store, &id, |draft| draft.rebase(&current));
                }
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[PRINCIPLE_TITLE])?;
                }
            }
            PrincipleMsg::DropEdits(key) => self.drop_principle_draft(window_id, cx, &key)?,
            PrincipleMsg::Delete(id) => {
                if let Some(seen) = principle_untracked(store, &id) {
                    let lost = principles.drafts().with(|drafts| {
                        let draft = drafts.get(&id).filter(|draft| draft.sent.is_none());
                        draft.map(PrincipleDraft::unsaved_text)
                    });
                    let message = format!(
                        "所有版本都会删除，过去的会话不受影响。{}",
                        lost.unwrap_or_default()
                    );
                    let seen = Box::new(seen);
                    let action = PendingConfirmAction::DeletePrinciple { seen, message };
                    self.request_confirm(window_id, cx, action)?;
                }
            }
            PrincipleMsg::ChangeDone(done) => {
                self.show_principle_change(store, *done);
                self.follow_history(window_id, cx, context, store)?;
                self.load_tasks(window_id, cx, context)?;
            }
            PrincipleMsg::OpenHistory(id) => {
                let Some(current) = principle_untracked(store, &id) else {
                    return Ok(());
                };
                let mut history = PrincipleHistory {
                    id,
                    by_keyboard: self.moves_by_keyboard(window_id, cx),
                    ..PrincipleHistory::default()
                };
                compare_with(&mut history, &current);
                principles.history().set(Some(history));
                self.read_versions(window_id, cx, context, store, None)?;
            }
            PrincipleMsg::CloseHistory => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                principles.history_button_takes_focus().set(by_keyboard);
                principles.history().set(None);
            }
            PrincipleMsg::ReadVersions => {
                let last = principles.history().with(|history| {
                    let history = history.as_ref().filter(|history| !history.reading)?;
                    let is_newest =
                        |version: &&AssetVersion| version.number >= history.compared_with;
                    let from_top = history.versions.first().filter(is_newest).is_none();
                    let last = history.versions.last().filter(|_| !from_top);
                    Some(last.map(|version| version.number))
                });
                if let Some(before) = last {
                    self.read_versions(window_id, cx, context, store, before)?;
                }
            }
            PrincipleMsg::VersionsRead { id, before, read } => {
                edit_history(store, &id, |history| {
                    history.reading = false;
                    history.read_failed = read.is_none();
                    if let Some(read) = read {
                        let mut below = Vec::new();
                        if before.is_none() {
                            below = std::mem::take(&mut history.versions);
                        }
                        history.versions.extend(read.items);
                        let last = history.versions.last().map(|version| version.number);
                        below.retain(|version| Some(version.number) < last);
                        let joins = |next: &AssetVersion| Some(next.number + 1) == last;
                        if below.first().is_some_and(joins) {
                            history.versions.extend(below);
                        } else {
                            history.has_older = read.has_older;
                        }
                    }
                });
            }
            PrincipleMsg::Restore(id) => {
                let chosen = principles.history().with(|history| {
                    let history = history.as_ref().filter(|history| history.id == id)?;
                    // The second press of a double click does not take what just appeared.
                    let was_seen = history
                        .moved_on
                        .is_none_or(|at| at.elapsed() >= DOUBLE_CLICK);
                    let chosen = history.chosen.as_ref()?;
                    (was_seen && !history.restoring).then_some(chosen.number)
                });
                if let Some(version) = chosen {
                    let by_keyboard = self.moves_by_keyboard(window_id, cx);
                    edit_history(store, &id, |history| {
                        history.by_keyboard = by_keyboard;
                        history.restoring = true;
                        history.restore_failed = false;
                    });
                    let change = AssetChange::Restore { version };
                    self.change_principle(window_id, cx, context, &id, change)?;
                }
            }
        }
        Ok(())
    }

    /// Whether what was just pressed shows that it has the focus.
    fn moves_by_keyboard(&self, window_id: WindowId, cx: &AppContext) -> bool {
        let session = self.windows.get(&window_id);
        session.is_some_and(|session| cx.world().focus_visible(session.document).is_some())
    }

    /// Puts the focus on the first of `targets` that is there, if what had it is gone.
    fn go_on_at(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
        targets: &[&str],
    ) -> Result<(), DesktopError> {
        cx.flush_reactive()?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let world = cx.world();
        let focused = world.focused(session.document);
        if focused.is_some_and(|node| {
            is_node_visible_in_world(world, node) && !world.is_disabled_in_chain(node)
        }) {
            return Ok(());
        }
        let mut found = targets
            .iter()
            .filter_map(|target| session.targets.mounted_node_id(world, target));
        if let Some(node) = found.next() {
            let _ = cx.focus_node(session.document, node);
        }
        Ok(())
    }

    /// Forgets what the user entered, unless it is on its way to be saved.
    pub(in crate::app) fn drop_principle_draft(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        key: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let by_keyboard = self.moves_by_keyboard(window_id, cx);
        let drafts = store.project_page().principles().drafts();
        drafts.update(|drafts| {
            if drafts.get(key).is_some_and(|draft| draft.sent.is_none()) {
                drafts.remove(key);
            }
        });
        close_if_gone(store);
        if by_keyboard {
            self.go_on_at(window_id, cx, &[PRINCIPLE_TITLE, PRINCIPLES_NEW])?;
        }
        Ok(())
    }

    fn save_principle(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        key: &str,
    ) -> Result<(), DesktopError> {
        let drafts = store.project_page().principles().drafts();
        let Some(draft) = drafts.with(|drafts| drafts.get(key).cloned()) else {
            return Ok(());
        };
        if !draft.can_save(principle_untracked(store, key).as_ref()) {
            return Ok(());
        }
        edit_principle(store, key, |draft| {
            draft.sent = Some((draft.content.clone(), draft.usage));
            draft.failed = None;
        });
        let patch = draft.patch();
        if let Some(base) = draft.base {
            let change = AssetChange::Edit(patch);
            return self.run_principle_change(window_id, cx, context, base, change);
        }
        let (Some(project), Some(content)) = (project_of_new(key), patch.content) else {
            return Ok(());
        };
        let project = home_of_principles(store, project);
        let new = NewAsset {
            project_id: ProjectId::new(&project).map_err(HarnessError::from)?,
            content,
            usage: draft.usage,
        };
        let harness = self.harness_arc();
        let queue = TaskKey::project(project, "tasks.change");
        let created_key = key.to_owned();
        // Deleting the project drops the answer, but not what was already created.
        let stored = Arc::new(OnceLock::new());
        let created_asset = Arc::clone(&stored);
        let work = Task::new(window_id, queue, Policy::Queue, move |_| {
            let service = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                Arc::clone(harness.product_service())
            };
            let created = user_command()
                .map_err(CommandError::from)
                .and_then(|meta| service.execute(&meta, &ProductCommand::CreateAsset(new)));
            let result = match created {
                Ok(outcome) => {
                    let asset = outcome.asset().cloned();
                    if let Some(asset) = &asset {
                        let _ = created_asset.set(asset.clone());
                    }
                    asset.map(Box::new).ok_or_else(|| SAVE_FAILED.into())
                }
                Err(CommandError::Product(ProductError::InvalidState { .. })) => {
                    Err("项目已归档，不能新建原则".into())
                }
                Err(_) => Err(SAVE_FAILED.into()),
            };
            TaskOutcome::done(PrincipleMsg::Created {
                key: created_key,
                result,
            })
        });
        let key = key.to_owned();
        self.run_change(cx, context, window_id, work, move |app, shown| {
            if shown {
                return;
            }
            let Some(store) = app.windows.get(&window_id).map(|session| session.store) else {
                return;
            };
            if let Some(asset) = stored.get() {
                app.show_created_principle(store, &key, asset.clone());
            } else {
                edit_principle(store, &key, |draft| {
                    draft.sent = None;
                    draft.failed = Some(SAVE_FAILED.into());
                });
                settle_principle(store, &key);
            }
        })
    }

    /// Changes the principle as the window shows it.
    fn change_principle(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        id: &str,
        change: AssetChange,
    ) -> Result<(), DesktopError> {
        let store = self.windows.get(&window_id).map(|session| session.store);
        match store.and_then(|store| principle_untracked(store, id)) {
            Some(seen) => self.run_principle_change(window_id, cx, context, seen, change),
            None => Ok(()),
        }
    }

    pub(in crate::app) fn run_principle_change(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        seen: ProjectAsset,
        change: AssetChange,
    ) -> Result<(), DesktopError> {
        let harness = self.harness_arc();
        let log = self.project_page.own.clone();
        let id = seen.id.as_str().to_owned();
        // In one row with the changes of tasks, which name the principles.
        let key = TaskKey::project(seen.project_id.as_str(), "tasks.change");
        let changed = id.clone();
        // Deleting the project drops the answer, but not what was already changed.
        let answer = Arc::new(OnceLock::new());
        let answered = Arc::clone(&answer);
        let lost = change.clone();
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let service = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                Arc::clone(harness.product_service())
            };
            let result = log.apply_to_principle(window_id, &service, seen, &change);
            let _ = answered.set(result.clone());
            TaskOutcome::done(PrincipleMsg::ChangeDone(Box::new(PrincipleChangeDone {
                id: changed,
                change,
                result,
            })))
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            let store = app.windows.get(&window_id).map(|session| session.store);
            if let Some(store) = store.filter(|_| !shown) {
                let result = answer.get().cloned();
                let result = result
                    .unwrap_or_else(|| PrincipleChangeResult::Refused(SAVE_FAILED.to_owned()));
                let change = lost;
                // The versions are not in view any more, so a toast tells what became of them.
                edit_history(store, &id, |history| history.restoring = false);
                app.show_principle_change(store, PrincipleChangeDone { id, change, result });
            }
        })
    }

    /// Whether the user sees it now.
    fn show_created_principle(
        &mut self,
        store: Store<WorkbenchStore>,
        key: &str,
        asset: ProjectAsset,
    ) -> bool {
        let page = store.project_page();
        let principles = page.principles();
        let id = asset.id.as_str().to_owned();
        put_principle(store, asset.clone());
        principles.drafts().update(|drafts| {
            if let Some(mut draft) = drafts.remove(key) {
                draft.after_save(&asset);
                if draft.is_edited() {
                    drafts.insert(id.clone(), draft);
                }
            }
        });
        let was_open = principles.selected().get_untracked() == key;
        if was_open {
            show_principle(store, id);
        }
        let is_in_view = was_open
            && store.shell().active_tab().get_untracked() == WorkbenchTab::Tasks
            && nana_ui::runtime::view::untrack(|| project_view(store)) == ProjectPageView::Design;
        if !is_in_view {
            // The user went on to something else meanwhile.
            self.show_toast(store, "success", format!("已创建原则“{}”", asset.title()));
        }
        is_in_view
    }

    fn show_principle_change(&mut self, store: Store<WorkbenchStore>, done: PrincipleChangeDone) {
        let principles = store.project_page().principles();
        let id = done.id.as_str();
        // The user may have left the versions meanwhile.
        let is_restoring = principles.history().with(|history| {
            let history = history.as_ref().filter(|history| history.id == id);
            history.is_some_and(|history| history.restoring)
        });
        match (done.result, done.change) {
            (PrincipleChangeResult::Saved(asset), AssetChange::Restore { .. }) => {
                put_principle(store, (*asset).clone());
                let has_edits = principles.drafts().with(|drafts| drafts.contains_key(id));
                if has_edits {
                    edit_principle(store, id, |draft| {
                        if draft.sent.is_none() {
                            draft.rebase(&asset);
                        }
                    });
                }
                edit_history(store, id, |history| {
                    history.restoring = false;
                    compare_with(history, &asset);
                });
                if principles.drafts().with(|drafts| drafts.contains_key(id)) {
                    self.show_toast(store, "info", "已恢复，你没保存的修改还在");
                }
            }
            (PrincipleChangeResult::Saved(asset), _) => {
                put_principle(store, (*asset).clone());
                edit_principle(store, id, |draft| draft.after_save(&asset));
            }
            (PrincipleChangeResult::Deleted, change) => {
                principles
                    .all()
                    .update(|all| all.retain(|one| one.id.as_str() != id));
                if matches!(change, AssetChange::Delete) {
                    principles.drafts().update(|drafts| {
                        drafts.remove(id);
                    });
                    self.show_toast(store, "success", "已删除原则");
                } else {
                    edit_principle(store, id, |draft| draft.sent = None);
                    self.show_toast(store, "error", GONE);
                }
                close_if_gone(store);
            }
            (PrincipleChangeResult::Late(current), change) => {
                let title = current.title().to_owned();
                put_principle(store, *current);
                match change {
                    AssetChange::Restore { .. } if is_restoring => {
                        edit_history(store, id, |history| history.restoring = false)
                    }
                    AssetChange::Restore { .. } => {
                        let told = format!("“{title}”刚有新的修改，没有恢复旧版本");
                        self.show_toast(store, "error", told);
                    }
                    AssetChange::Delete => self.show_toast(store, "error", MOVED_ON),
                    _ => {
                        edit_principle(store, id, |draft| draft.sent = None);
                        settle_principle(store, id);
                    }
                }
            }
            (PrincipleChangeResult::Refused(reason), change) => match change {
                AssetChange::Restore { .. } if is_restoring => {
                    edit_history(store, id, |history| {
                        history.restoring = false;
                        history.restore_failed = true;
                    });
                }
                AssetChange::Restore { .. } => {
                    let current = principle_untracked(store, id);
                    let title = current.map(|current| current.title().to_owned());
                    let title = title.unwrap_or_default();
                    let told = format!("“{title}”没有恢复成功，请重试");
                    self.show_toast(store, "error", told);
                }
                AssetChange::Delete => self.show_toast(store, "error", reason),
                _ => {
                    edit_principle(store, id, |draft| {
                        draft.sent = None;
                        draft.failed = Some(reason);
                    });
                    settle_principle(store, id);
                }
            },
        }
    }

    /// Lets the versions that are shown follow the principle.
    pub(super) fn follow_history(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let history = store.project_page().principles().history();
        let Some((id, first)) = history.with(|history| {
            let history = history.as_ref()?;
            let first = history.versions.first().map(|version| version.number);
            Some((history.id.clone(), first))
        }) else {
            return Ok(());
        };
        let Some(current) = principle_untracked(store, &id) else {
            return Ok(());
        };
        let number = current.current.number;
        edit_history(store, &id, |history| {
            // What the user restores is on its way to become the current version.
            if history.compared_with != number && !history.restoring {
                history.compared_with = number;
                if history.chosen.is_some() {
                    history.moved_on = Some(Instant::now());
                }
            }
        });
        if first.is_some_and(|first| first < number) {
            self.read_versions(window_id, cx, context, store, None)?;
        }
        Ok(())
    }

    fn read_versions(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        before: Option<u32>,
    ) -> Result<(), DesktopError> {
        let history = store.project_page().principles().history();
        let id = history.with(|history| history.as_ref().map(|history| history.id.clone()));
        let Some(id) = id else {
            return Ok(());
        };
        edit_history(store, &id, |history| {
            history.reading = true;
            history.read_failed = false;
        });
        let asset = ProjectAssetId::new(&id).map_err(HarnessError::from)?;
        let service = Arc::clone(self.harness_read().product_service());
        let key = TaskKey::window(window_id, "principles.versions");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let read = service.asset_versions(&asset, before, VERSIONS).ok();
            TaskOutcome::done(PrincipleMsg::VersionsRead { id, before, read })
        });
        self.run_task(cx, context, work)
    }
}
