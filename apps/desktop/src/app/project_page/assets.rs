//! The user's changes of design principles and diagrams, and their versions.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use lilia_contracts::{AssetContent, AssetKind, AssetVersion, ProjectAsset};
use lilia_harness::{WorkspaceSandbox, git_head_commit, git_moved_on_since};
use lilia_product::{AssetChange, AssetPatch, NewAsset, diagram_prompt};

use super::*;
use crate::app::DOUBLE_CLICK;
use crate::messages::{AssetChangeDone, AssetChangeResult, AssetMsg};
use crate::store::{
    AssetDraft, AssetHistory, DiagramPart, asset_kind_name, asset_untracked, edit_asset,
    edited_diagram_untracked, home_of_assets, new_asset_key, project_of_new, project_view,
    remove_part, says_the_same, settle_asset, this_asset,
};

use crate::target_ids::{
    ASSET_TITLE, DESIGN_NEW, DIAGRAM_ADD_EDGE, DIAGRAM_ADD_NODE, asset_row_target_id,
    is_node_visible_in_world,
};

/// How many versions are read at a time.
const VERSIONS: u32 = 20;

impl OwnLog {
    fn apply_to_asset(
        &self,
        window: WindowId,
        service: &ProductService,
        mut seen: ProjectAsset,
        change: &AssetChange,
    ) -> AssetChangeResult {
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
                    return saved.map_or(AssetChangeResult::Deleted, AssetChangeResult::Saved);
                }
                Err(error) => error,
            };
            let Some(current) = error.current_asset() else {
                return match error {
                    CommandError::Product(ProductError::NotFound { entity, .. })
                        if entity == "project_asset" =>
                    {
                        AssetChangeResult::Deleted
                    }
                    _ => AssetChangeResult::Refused(SAVE_FAILED.into()),
                };
            };
            let stands = match change {
                AssetChange::Restore { .. } => current.current.number == seen.current.number,
                _ => says_the_same(&seen, current),
            };
            if !stands || tries == ADDING_TRIES {
                return AssetChangeResult::Late(Box::new(current.clone()));
            }
            seen = current.clone();
        }
    }
}

fn gone(kind: AssetKind) -> String {
    format!("{}已被删除", this_asset(kind))
}

/// A diagram remembers which code it was written about.
fn note_commit(content: &mut AssetContent, sandbox: Option<&WorkspaceSandbox>) {
    if let AssetContent::Diagram(diagram) = content {
        diagram.commit = sandbox.and_then(git_head_commit);
    }
}

pub(super) fn choosing_refusal(error: &ProductError, archived: bool) -> String {
    match error {
        ProductError::NotFound { entity, .. } if entity == "project_asset" => {
            gone(AssetKind::Principle)
        }
        ProductError::InvalidState { .. } if !archived => "这条原则已停用，请先启用".into(),
        error => refusal(error, archived),
    }
}

/// Keeps what is newer than the read or could not be read, and what the user entered.
pub(super) fn show_loaded_assets(store: Store<WorkbenchStore>, loaded: &mut TasksLoaded) {
    let assets = store.project_page().assets();
    let shown = assets.all().get_untracked();
    for one in &mut loaded.assets {
        if let Some(newer) = shown
            .iter()
            .find(|other| other.id == one.id && other.revision > one.revision)
        {
            *one = newer.clone();
        }
    }
    let failed = std::mem::take(&mut loaded.failed_assets);
    let read: BTreeSet<_> = loaded.assets.iter().map(|one| one.id.clone()).collect();
    let default = lilia_contracts::default_workspace_project_id();
    let kept = shown.into_iter().filter(|one| {
        let project = one.project_id.as_str();
        let is_moved = !loaded.projects.contains(project);
        let project = if is_moved { default.as_str() } else { project };
        failed.contains(project) && !read.contains(&one.id)
    });
    loaded.assets.extend(kept);
    assets.all().set(std::mem::take(&mut loaded.assets));
    assets.failed_projects().set(failed);

    let deleted = assets.drafts().with(|drafts| {
        let projects = drafts.iter().filter_map(|(key, draft)| draft.project(key));
        let deleted = projects.filter(|project| !loaded.projects.contains(*project));
        deleted.map(String::from).collect()
    });
    assets.deleted_projects().set(deleted);
    let edited: Vec<String> = assets
        .drafts()
        .with(|drafts| drafts.keys().cloned().collect());
    for id in edited {
        settle_asset(store, &id);
    }
    close_if_gone(store);
}

/// Leaves an asset that is neither stored nor edited.
fn close_if_gone(store: Store<WorkbenchStore>) {
    let assets = store.project_page().assets();
    let selected = assets.selected().get_untracked();
    if selected.is_empty() || asset_untracked(store, &selected).is_some() {
        return;
    }
    assets.history().set(None);
    if !assets
        .drafts()
        .with(|drafts| drafts.contains_key(&selected))
    {
        assets.selected().set(String::new());
    }
}

fn put_asset(store: Store<WorkbenchStore>, asset: ProjectAsset) {
    let all = store.project_page().assets().all();
    all.update(|all| match all.iter_mut().find(|one| one.id == asset.id) {
        Some(shown) if shown.revision < asset.revision => *shown = asset,
        Some(_) => {}
        None => all.push(asset),
    });
}

/// Changes the versions that are shown, if they are those of `id`.
fn edit_history(store: Store<WorkbenchStore>, id: &str, edit: impl FnOnce(&mut AssetHistory)) {
    let history = store.project_page().assets().history();
    if history.with(|history| history.as_ref().is_some_and(|history| history.id == id)) {
        history.update(|history| {
            if let Some(history) = history {
                edit(history);
            }
        });
    }
}

/// The user's own change made `asset` the current version.
fn compare_with(history: &mut AssetHistory, asset: &ProjectAsset) {
    history.compared_with = asset.current.number;
    history.chosen = None;
    history.moved_on = None;
    history.takes_focus = history.by_keyboard;
}

impl LiliaDesktopApp {
    pub(super) fn handle_asset_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        message: AssetMsg,
    ) -> Result<(), DesktopError> {
        let page = store.project_page();
        let assets = page.assets();
        match message {
            AssetMsg::Open(key) => {
                show_asset(store, key);
                self.look_for_newer_code(window_id, cx, context, store)?;
            }
            AssetMsg::OpenNew(kind) => {
                let key = new_asset_key(kind, &page.project_id().get_untracked());
                assets.drafts().update(|drafts| {
                    drafts
                        .entry(key.clone())
                        .or_insert_with(|| AssetDraft::blank(kind));
                });
                show_asset(store, key);
            }
            AssetMsg::CancelNew(key) => {
                let draft = assets.drafts().with(|drafts| drafts.get(&key).cloned());
                let edited = draft.filter(|draft| draft.sent.is_none() && draft.is_edited());
                if let Some(draft) = edited {
                    let kind = draft.content.kind();
                    let action = PendingConfirmAction::DropNewAsset { kind, key };
                    self.request_confirm(window_id, cx, action)?;
                } else {
                    self.drop_asset_draft(window_id, cx, &key)?;
                }
            }
            AssetMsg::Close => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                let row = asset_row_target_id(&assets.selected().get_untracked());
                show_asset(store, String::new());
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[&row, DESIGN_NEW])?;
                }
            }
            AssetMsg::Save(key) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                self.save_asset(window_id, cx, context, store, &key)?;
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[ASSET_TITLE])?;
                }
            }
            AssetMsg::Created { key, result } => {
                match result {
                    Ok(asset) => {
                        if self.show_created_asset(store, &key, *asset) {
                            self.go_on_at(window_id, cx, &[ASSET_TITLE])?;
                        }
                    }
                    Err(reason) => edit_asset(store, &key, |draft| {
                        draft.sent = None;
                        draft.failed = Some(reason);
                    }),
                }
                self.load_tasks(window_id, cx, context)?;
            }
            AssetMsg::KeepEdits(id) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                if let Some(current) = asset_untracked(store, &id) {
                    edit_asset(store, &id, |draft| draft.rebase(&current));
                }
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[ASSET_TITLE])?;
                }
            }
            AssetMsg::LostSeen(id) => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                edit_asset(store, &id, |draft| draft.lost.clear());
                if by_keyboard {
                    self.go_on_at(window_id, cx, &[ASSET_TITLE])?;
                }
            }
            AssetMsg::DropEdits(key) => self.drop_asset_draft(window_id, cx, &key)?,
            AssetMsg::Delete(id) => {
                if let Some(seen) = asset_untracked(store, &id) {
                    let lost = assets.drafts().with(|drafts| {
                        let draft = drafts.get(&id).filter(|draft| draft.sent.is_none());
                        draft.map(AssetDraft::unsaved_text)
                    });
                    let message = format!(
                        "所有版本都会删除，过去的会话不受影响。{}",
                        lost.unwrap_or_default()
                    );
                    let seen = Box::new(seen);
                    let action = PendingConfirmAction::DeleteAsset { seen, message };
                    self.request_confirm(window_id, cx, action)?;
                }
            }
            AssetMsg::ChangeDone(done) => {
                self.show_asset_change(store, *done);
                self.follow_history(window_id, cx, context, store)?;
                self.look_for_newer_code(window_id, cx, context, store)?;
                self.load_tasks(window_id, cx, context)?;
            }
            AssetMsg::RemovePart { key, part } => {
                self.ask_to_remove_part(window_id, cx, store, key, part)?;
            }
            AssetMsg::CodeLookedAt { commit, has_newer } => {
                assets.outdated_commit().set(has_newer.then_some(commit));
            }
            AssetMsg::LetAgentDraw(id) => {
                let asset = id.as_deref().and_then(|id| asset_untracked(store, id));
                if id.is_some() && asset.is_none() {
                    return Ok(());
                }
                let project = asset.as_ref().map_or_else(
                    || page.project_id().get_untracked(),
                    |asset| asset.project_id.as_str().to_owned(),
                );
                let project = ProjectId::new(&project).map_err(HarnessError::from)?;
                let key = id.unwrap_or_else(|| new_asset_key(AssetKind::Diagram, project.as_str()));
                self.open_new_conversation(window_id, cx, context, store, &key, move |harness| {
                    let title = asset.as_ref().map_or("架构图", |asset| asset.title());
                    let created = create_conversation(harness, &project, title, |_| Ok(()))?;
                    let prompt = diagram_prompt(asset.as_ref().map(|asset| asset.title()));
                    Ok((project, created, prompt))
                })?;
            }
            AssetMsg::OpenHistory(id) => {
                let Some(current) = asset_untracked(store, &id) else {
                    return Ok(());
                };
                let mut history = AssetHistory {
                    id,
                    by_keyboard: self.moves_by_keyboard(window_id, cx),
                    ..AssetHistory::default()
                };
                compare_with(&mut history, &current);
                assets.history().set(Some(history));
                self.read_versions(window_id, cx, context, store, None)?;
            }
            AssetMsg::CloseHistory => {
                let by_keyboard = self.moves_by_keyboard(window_id, cx);
                assets.history_button_takes_focus().set(by_keyboard);
                assets.history().set(None);
            }
            AssetMsg::ReadVersions => {
                let last = assets.history().with(|history| {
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
            AssetMsg::VersionsRead { id, before, read } => {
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
            AssetMsg::Restore(id) => {
                let chosen = assets.history().with(|history| {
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
                    self.change_asset(window_id, cx, context, &id, change)?;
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
    pub(in crate::app) fn drop_asset_draft(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        key: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let by_keyboard = self.moves_by_keyboard(window_id, cx);
        let drafts = store.project_page().assets().drafts();
        drafts.update(|drafts| {
            if drafts.get(key).is_some_and(|draft| draft.sent.is_none()) {
                drafts.remove(key);
            }
        });
        close_if_gone(store);
        if by_keyboard {
            self.go_on_at(window_id, cx, &[ASSET_TITLE, DESIGN_NEW])?;
        }
        Ok(())
    }

    fn save_asset(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        key: &str,
    ) -> Result<(), DesktopError> {
        let drafts = store.project_page().assets().drafts();
        let Some(draft) = drafts.with(|drafts| drafts.get(key).cloned()) else {
            return Ok(());
        };
        if !draft.can_save(asset_untracked(store, key).as_ref()) {
            return Ok(());
        }
        edit_asset(store, key, |draft| {
            draft.sent = Some((draft.content.clone(), draft.usage));
            draft.failed = None;
        });
        let patch = draft.patch();
        if let Some(base) = draft.base {
            let change = AssetChange::Edit(patch);
            return self.run_asset_change(window_id, cx, context, base, change);
        }
        let (Some(project), Some(mut content)) = (project_of_new(key), patch.content) else {
            return Ok(());
        };
        let project = home_of_assets(store, project);
        let project_id = ProjectId::new(&project).map_err(HarnessError::from)?;
        let kind = content.kind();
        let harness = self.harness_arc();
        let queue = TaskKey::project(project, "tasks.change");
        let created_key = key.to_owned();
        // Deleting the project drops the answer, but not what was already created.
        let stored = Arc::new(OnceLock::new());
        let created_asset = Arc::clone(&stored);
        let work = Task::new(window_id, queue, Policy::Queue, move |_| {
            let (service, sandbox) = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                let sandbox = harness.workspace_sandbox(&project_id).ok();
                (Arc::clone(harness.product_service()), sandbox)
            };
            note_commit(&mut content, sandbox.as_ref());
            let new = NewAsset {
                project_id,
                content,
                usage: draft.usage,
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
                    Err(format!("项目已归档，不能新建{}", asset_kind_name(kind)))
                }
                Err(_) => Err(SAVE_FAILED.into()),
            };
            TaskOutcome::done(AssetMsg::Created {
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
                app.show_created_asset(store, &key, asset.clone());
            } else {
                edit_asset(store, &key, |draft| {
                    draft.sent = None;
                    draft.failed = Some(SAVE_FAILED.into());
                });
                settle_asset(store, &key);
            }
        })
    }

    /// Changes the asset as the window shows it.
    fn change_asset(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        id: &str,
        change: AssetChange,
    ) -> Result<(), DesktopError> {
        let store = self.windows.get(&window_id).map(|session| session.store);
        match store.and_then(|store| asset_untracked(store, id)) {
            Some(seen) => self.run_asset_change(window_id, cx, context, seen, change),
            None => Ok(()),
        }
    }

    pub(in crate::app) fn run_asset_change(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        seen: ProjectAsset,
        mut change: AssetChange,
    ) -> Result<(), DesktopError> {
        let harness = self.harness_arc();
        let log = self.project_page.own.clone();
        let id = seen.id.as_str().to_owned();
        // In one row with the changes of tasks, which name the principles.
        let key = TaskKey::project(seen.project_id.as_str(), "tasks.change");
        let changed = id.clone();
        let kind = seen.current.content.kind();
        // Deleting the project drops the answer, but not what was already changed.
        let answer = Arc::new(OnceLock::new());
        let answered = Arc::clone(&answer);
        let lost = change.clone();
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let (service, sandbox) = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                let sandbox = harness.workspace_sandbox(&seen.project_id).ok();
                (Arc::clone(harness.product_service()), sandbox)
            };
            if let AssetChange::Edit(AssetPatch {
                content: Some(content),
                ..
            }) = &mut change
            {
                note_commit(content, sandbox.as_ref());
            }
            let result = log.apply_to_asset(window_id, &service, seen, &change);
            let _ = answered.set(result.clone());
            TaskOutcome::done(AssetMsg::ChangeDone(Box::new(AssetChangeDone {
                id: changed,
                kind,
                change,
                result,
            })))
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            let store = app.windows.get(&window_id).map(|session| session.store);
            if let Some(store) = store.filter(|_| !shown) {
                let result = answer.get().cloned();
                let result =
                    result.unwrap_or_else(|| AssetChangeResult::Refused(SAVE_FAILED.to_owned()));
                let change = lost;
                // The versions are not in view any more, so a toast tells what became of them.
                edit_history(store, &id, |history| history.restoring = false);
                app.show_asset_change(
                    store,
                    AssetChangeDone {
                        id,
                        kind,
                        change,
                        result,
                    },
                );
            }
        })
    }

    /// Whether the user sees it now.
    fn show_created_asset(
        &mut self,
        store: Store<WorkbenchStore>,
        key: &str,
        asset: ProjectAsset,
    ) -> bool {
        let page = store.project_page();
        let assets = page.assets();
        let id = asset.id.as_str().to_owned();
        put_asset(store, asset.clone());
        assets.drafts().update(|drafts| {
            if let Some(mut draft) = drafts.remove(key) {
                draft.after_save(&asset);
                if draft.is_edited() {
                    drafts.insert(id.clone(), draft);
                }
            }
        });
        let was_open = assets.selected().get_untracked() == key;
        if was_open {
            show_asset(store, id);
        }
        let is_in_view = was_open
            && store.shell().active_tab().get_untracked() == WorkbenchTab::Tasks
            && nana_ui::runtime::view::untrack(|| project_view(store)) == ProjectPageView::Design;
        if !is_in_view {
            // The user went on to something else meanwhile.
            self.show_toast(store, "success", {
                let kind = asset_kind_name(asset.current.content.kind());
                format!("已创建{kind}“{}”", asset.title())
            });
        }
        is_in_view
    }

    fn show_asset_change(&mut self, store: Store<WorkbenchStore>, done: AssetChangeDone) {
        let assets = store.project_page().assets();
        let id = done.id.as_str();
        // The user may have left the versions meanwhile.
        let is_restoring = assets.history().with(|history| {
            let history = history.as_ref().filter(|history| history.id == id);
            history.is_some_and(|history| history.restoring)
        });
        match (done.result, done.change) {
            (AssetChangeResult::Saved(asset), AssetChange::Restore { .. }) => {
                put_asset(store, (*asset).clone());
                let has_edits = assets.drafts().with(|drafts| drafts.contains_key(id));
                if has_edits {
                    edit_asset(store, id, |draft| {
                        if draft.sent.is_none() {
                            draft.rebase(&asset);
                        }
                    });
                }
                edit_history(store, id, |history| {
                    history.restoring = false;
                    compare_with(history, &asset);
                });
                if assets.drafts().with(|drafts| drafts.contains_key(id)) {
                    self.show_toast(store, "info", "已恢复，你没保存的修改还在");
                }
            }
            (AssetChangeResult::Saved(asset), _) => {
                put_asset(store, (*asset).clone());
                edit_asset(store, id, |draft| draft.after_save(&asset));
            }
            (AssetChangeResult::Deleted, change) => {
                assets
                    .all()
                    .update(|all| all.retain(|one| one.id.as_str() != id));
                if matches!(change, AssetChange::Delete) {
                    assets.drafts().update(|drafts| {
                        drafts.remove(id);
                    });
                    self.show_toast(
                        store,
                        "success",
                        format!("已删除{}", asset_kind_name(done.kind)),
                    );
                } else {
                    edit_asset(store, id, |draft| draft.sent = None);
                    self.show_toast(store, "error", gone(done.kind));
                }
                close_if_gone(store);
            }
            (AssetChangeResult::Late(current), change) => {
                let title = current.title().to_owned();
                put_asset(store, *current);
                match change {
                    AssetChange::Restore { .. } if is_restoring => {
                        edit_history(store, id, |history| history.restoring = false)
                    }
                    AssetChange::Restore { .. } => {
                        let told = format!("“{title}”刚有新的修改，没有恢复旧版本");
                        self.show_toast(store, "error", told);
                    }
                    AssetChange::Delete => {
                        let told = format!("{}刚有新的修改，请再看一次", this_asset(done.kind));
                        self.show_toast(store, "error", told);
                    }
                    _ => {
                        edit_asset(store, id, |draft| draft.sent = None);
                        settle_asset(store, id);
                    }
                }
            }
            (AssetChangeResult::Refused(reason), change) => match change {
                AssetChange::Restore { .. } if is_restoring => {
                    edit_history(store, id, |history| {
                        history.restoring = false;
                        history.restore_failed = true;
                    });
                }
                AssetChange::Restore { .. } => {
                    let current = asset_untracked(store, id);
                    let title = current.map(|current| current.title().to_owned());
                    let title = title.unwrap_or_default();
                    let told = format!("“{title}”没有恢复成功，请重试");
                    self.show_toast(store, "error", told);
                }
                AssetChange::Delete => self.show_toast(store, "error", reason),
                _ => {
                    edit_asset(store, id, |draft| {
                        draft.sent = None;
                        draft.failed = Some(reason);
                    });
                    settle_asset(store, id);
                }
            },
        }
    }

    /// Lets the versions that are shown follow the asset.
    pub(super) fn follow_history(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let history = store.project_page().assets().history();
        let Some((id, first)) = history.with(|history| {
            let history = history.as_ref()?;
            let first = history.versions.first().map(|version| version.number);
            Some((history.id.clone(), first))
        }) else {
            return Ok(());
        };
        let Some(current) = asset_untracked(store, &id) else {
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
        let history = store.project_page().assets().history();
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
        let key = TaskKey::window(window_id, "assets.versions");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let read = service.asset_versions(&asset, before, VERSIONS).ok();
            TaskOutcome::done(AssetMsg::VersionsRead { id, before, read })
        });
        self.run_task(cx, context, work)
    }

    /// Finds out whether the code went on since the selected diagram was written.
    pub(super) fn look_for_newer_code(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let assets = store.project_page().assets();
        let selected = asset_untracked(store, &assets.selected().get_untracked());
        let written = selected.and_then(|asset| {
            let commit = asset.current.content.as_diagram()?.commit.clone()?;
            Some((asset.project_id, commit))
        });
        let Some((project, commit)) = written else {
            return Ok(());
        };
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "assets.code");
        let work = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            let sandbox = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                harness.workspace_sandbox(&project).ok()
            };
            let has_newer = sandbox.and_then(|sandbox| git_moved_on_since(&sandbox, &commit));
            TaskOutcome::done(AssetMsg::CodeLookedAt {
                commit,
                has_newer: has_newer.unwrap_or_default(),
            })
        });
        self.run_task(cx, context, work)
    }

    fn ask_to_remove_part(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        key: String,
        part: DiagramPart,
    ) -> Result<(), DesktopError> {
        if let DiagramPart::Node(id) = &part {
            let found = edited_diagram_untracked(store, &key).and_then(|diagram| {
                let name = diagram.node(id)?.name.clone();
                Some((name, diagram.edges_at(id)))
            });
            if let Some((name, edges)) = found.filter(|(_, edges)| *edges > 0) {
                let id = id.clone();
                let action = PendingConfirmAction::RemoveNode {
                    key,
                    id,
                    name,
                    edges,
                };
                return self.request_confirm(window_id, cx, action);
            }
        }
        self.remove_diagram_part(window_id, cx, &key, &part)
    }

    /// Only from what the user edits, until that is saved.
    pub(in crate::app) fn remove_diagram_part(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        key: &str,
        part: &DiagramPart,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let by_keyboard = self.moves_by_keyboard(window_id, cx);
        edit_asset(store, key, |draft| {
            if let AssetContent::Diagram(diagram) = &mut draft.content {
                remove_part(diagram, part);
            }
        });
        if by_keyboard {
            let add = match part {
                DiagramPart::Node(_) => DIAGRAM_ADD_NODE,
                DiagramPart::Edge { .. } => DIAGRAM_ADD_EDGE,
            };
            self.go_on_at(window_id, cx, &[add, ASSET_TITLE])?;
        }
        Ok(())
    }
}
