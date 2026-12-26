//! The user's changes of milestones.

use lilia_contracts::{ProductMilestone, ProductMilestoneStatus};
use lilia_product::{
    MilestoneChange, NewMilestone, milestone_note_prompt, milestone_progress, milestone_prompt,
};
use nana_ui::runtime::view::untrack;

use super::*;
use crate::messages::{MilestoneChangeDone, MilestoneChangeResult, MilestoneMsg};
use crate::store::{
    MilestoneDraft, NewMilestoneDraft, NewMilestoneDraftStoreFields, delete_milestone_message,
    differs_only_in_place, edit_milestone_draft, milestone_before, milestone_untracked,
    shown_milestone,
};

const GONE: &str = "里程碑已不存在";

/// Whether the change stands beside what others do to the milestone meanwhile.
fn fits_any_version(change: &MilestoneChange) -> bool {
    matches!(change, MilestoneChange::Reorder { .. })
}

fn completing(despite_unfinished: bool) -> MilestoneChange {
    MilestoneChange::SetStatus {
        status: ProductMilestoneStatus::Completed,
        despite_unfinished,
    }
}

impl OwnLog {
    /// The milestone the change was made to and how that went.
    fn apply_to_milestone(
        &self,
        window: WindowId,
        service: &ProductService,
        seen: ProductMilestone,
        change: &MilestoneChange,
    ) -> (ProductMilestone, MilestoneChangeResult) {
        let mut before = seen;
        let mut tries = 0;
        loop {
            tries += 1;
            let command = ProductCommand::ChangeMilestone {
                id: before.id.clone(),
                change: change.clone(),
            };
            let ran = self.run_on(
                window,
                service,
                before.id.as_str(),
                before.revision,
                &command,
            );
            let result = match ran {
                Ok(outcome) => outcome
                    .milestone()
                    .map_or(MilestoneChangeResult::Deleted, |milestone| {
                        MilestoneChangeResult::Saved(Box::new(milestone.clone()))
                    }),
                Err(CommandError::UnfinishedTasks { .. }) => MilestoneChangeResult::Unfinished,
                Err(error) => match error.current_milestone() {
                    Some(current)
                        if tries < ADDING_TRIES
                            && (fits_any_version(change)
                                || differs_only_in_place(&before, current)) =>
                    {
                        before = current.clone();
                        continue;
                    }
                    Some(current) if !fits_any_version(change) => {
                        MilestoneChangeResult::Late(Box::new(current.clone()))
                    }
                    _ => MilestoneChangeResult::Refused(refusal(&error)),
                },
            };
            return (before, result);
        }
    }
}

fn refusal(error: &CommandError) -> String {
    match error {
        CommandError::Product(ProductError::NotFound { .. }) => GONE.into(),
        CommandError::Product(ProductError::InvalidState { .. }) => {
            "已完成或已取消的里程碑，请先改回计划中或进行中".into()
        }
        CommandError::Product(ProductError::InvalidInput { field, .. }) if field == "due_date" => {
            "截止日期不能早于开始日期".into()
        }
        CommandError::Product(ProductError::InvalidInput { .. }) => "内容不完整，没有保存".into(),
        _ => SAVE_FAILED.into(),
    }
}

pub(super) fn joining_refusal(error: &ProductError, archived: bool) -> String {
    match error {
        ProductError::NotFound { entity, .. } if entity == "milestone" => GONE.into(),
        ProductError::InvalidState { .. } if !archived => {
            "里程碑已完成或已取消，请先改回计划中或进行中".into()
        }
        error => super::refusal(error, archived),
    }
}

/// Keeps what is newer than the read or could not be read.
pub(super) fn show_loaded_milestones(store: Store<WorkbenchStore>, loaded: &mut TasksLoaded) {
    let page = store.project_page();
    let shown = page.milestones().get_untracked();
    for milestone in &mut loaded.milestones {
        if let Some(newer) = shown
            .iter()
            .find(|other| other.id == milestone.id && other.revision > milestone.revision)
        {
            *milestone = newer.clone();
        }
    }
    let kept = shown
        .into_iter()
        .filter(|one| loaded.failed_projects.contains(one.project_id.as_str()))
        .collect::<Vec<_>>();
    let mut notes = page.milestone_notes().get_untracked();
    notes.retain(|note| kept.iter().any(|one| one.id == note.milestone_id));
    loaded.milestone_notes.extend(notes);
    page.milestone_notes()
        .set(std::mem::take(&mut loaded.milestone_notes));
    loaded.milestones.extend(kept);
    page.milestones()
        .set(std::mem::take(&mut loaded.milestones));
}

/// Brings what the window remembers of the milestones in line with those just shown.
pub(super) fn settle_milestones(store: Store<WorkbenchStore>, own: &OwnChanges) {
    let page = store.project_page();
    let drafts = page.milestone_drafts();
    let edited: Vec<String> = drafts.with(|drafts| drafts.keys().cloned().collect());
    for id in edited {
        settle_milestone_draft(store, &id, own);
    }
    let is_gone = |id: &str| milestone_untracked(store, id).is_none();
    let selected = page.selected_milestone().get_untracked();
    if is_gone(&selected) && !drafts.with(|drafts| drafts.contains_key(&selected)) {
        page.selected_milestone().set(String::new());
    }
    if let Some(filter) = page.milestone_filter().get_untracked()
        && is_gone(&filter)
    {
        page.milestone_filter().set(None);
    }
    if let Some(id) = page.complete_early().get_untracked()
        && !has_unfinished_tasks(store, &id)
    {
        page.complete_early().set(None);
    }
}

fn has_unfinished_tasks(store: Store<WorkbenchStore>, id: &str) -> bool {
    let tasks = store.project_page().tasks().get_untracked();
    milestone_untracked(store, id).is_some_and(|milestone| {
        !milestone_progress(&milestone.id, &tasks)
            .unfinished
            .is_empty()
    })
}

fn put_milestone(store: Store<WorkbenchStore>, milestone: ProductMilestone) {
    store.project_page().milestones().update(|milestones| {
        match milestones.iter_mut().find(|one| one.id == milestone.id) {
            Some(shown) if shown.revision < milestone.revision => *shown = milestone,
            Some(_) => {}
            None => milestones.push(milestone),
        }
    });
}

/// Moves the draft on if only the user changed the milestone since it was begun, or others at
/// most its place.
fn settle_milestone_draft(store: Store<WorkbenchStore>, id: &str, own: &OwnChanges) {
    let Some(current) = milestone_untracked(store, id) else {
        return;
    };
    edit_milestone_draft(store, id, |draft| {
        let (base, now) = (draft.base.revision, current.revision);
        let own = own.get(id);
        let ours = own.is_some_and(|own| covers(*own, base) && covers(*own, now));
        if ours || !draft.conflicts_with(&current) {
            draft.rebase(&current);
        }
    });
}

impl LiliaDesktopApp {
    pub(super) fn handle_milestone_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        message: MilestoneMsg,
    ) -> Result<(), DesktopError> {
        let page = store.project_page();
        match message {
            MilestoneMsg::Select(id) => {
                let is_gone = !id.is_empty() && untrack(|| shown_milestone(store, &id)).is_none();
                if is_gone && page.loaded().get_untracked() {
                    self.show_toast(store, "error", GONE);
                    return Ok(());
                }
                show_project_view(store, ProjectPageView::Milestones);
                page.selected_milestone().set(id);
            }
            MilestoneMsg::Change { id, change } => {
                self.change_milestone(window_id, cx, context, &id, change)?
            }
            MilestoneMsg::Complete(id) => {
                if has_unfinished_tasks(store, &id) {
                    page.complete_early().set(Some(id));
                } else {
                    self.change_milestone(window_id, cx, context, &id, completing(false))?
                }
            }
            MilestoneMsg::CompleteAnyway(id) => {
                page.complete_early().set(None);
                self.change_milestone(window_id, cx, context, &id, completing(true))?
            }
            MilestoneMsg::Move { id, before } => {
                let Some(moved) = milestone_untracked(store, &id) else {
                    return Ok(());
                };
                let after = page
                    .milestones()
                    .with(|all| milestone_before(all, &moved, before.as_deref()));
                page.milestones().update(|all| {
                    all.retain(|other| other.id != moved.id);
                    let place = all
                        .iter()
                        .position(|other| Some(&other.id) == after.as_ref());
                    all.insert(place.map_or(0, |place| place + 1), moved);
                });
                let change = MilestoneChange::Reorder { after };
                self.change_milestone(window_id, cx, context, &id, change)?
            }
            MilestoneMsg::Save { id, field } => {
                self.save_milestone_field(window_id, cx, context, store, &id, field)?
            }
            MilestoneMsg::Leave(id) => {
                self.save_typed_milestone(window_id, cx, context, store, &id)?
            }
            MilestoneMsg::SaveEdits(id) => {
                edit_milestone_draft(store, &id, |draft| draft.unsaved = false);
                self.save_typed_milestone(window_id, cx, context, store, &id)?
            }
            MilestoneMsg::KeepEdits(id) => {
                let Some(current) = milestone_untracked(store, &id) else {
                    return Ok(());
                };
                let mut refused = Vec::new();
                edit_milestone_draft(store, &id, |draft| {
                    draft.rebase(&current);
                    refused = std::mem::take(&mut draft.refused);
                });
                for change in refused {
                    self.change_milestone(window_id, cx, context, &id, change)?;
                }
                self.save_typed_milestone(window_id, cx, context, store, &id)?
            }
            MilestoneMsg::DropEdits(id) => {
                page.milestone_drafts().update(|drafts| {
                    drafts.remove(&id);
                });
                if milestone_untracked(store, &id).is_none()
                    && page.selected_milestone().get_untracked() == id
                {
                    page.selected_milestone().set(String::new());
                }
            }
            MilestoneMsg::ChangeDone(done) => {
                self.show_milestone_change(store, *done);
                self.load_tasks(window_id, cx, context)?;
            }
            MilestoneMsg::Delete(id) => {
                if let Some(milestone) = milestone_untracked(store, &id) {
                    let draft = page
                        .milestone_drafts()
                        .with(|drafts| drafts.get(&id).cloned());
                    let mut lost = draft.map(|draft| draft.typed()).unwrap_or_default();
                    lost.retain(|field| {
                        let slot = (window_id, id.clone(), *field);
                        !self.project_page.saving_milestones.contains_key(&slot)
                    });
                    let message = page
                        .tasks()
                        .with(|tasks| delete_milestone_message(&milestone, tasks, &lost));
                    let seen = Box::new(milestone);
                    let action = PendingConfirmAction::DeleteMilestone { seen, message };
                    self.request_confirm(window_id, cx, action)?;
                }
            }
            MilestoneMsg::OpenNew => page.new_milestone_open().set(true),
            MilestoneMsg::HideNew => page.new_milestone_open().set(false),
            MilestoneMsg::CancelNew => {
                page.new_milestone_open().set(false);
                if !page.new_milestone().creating().get_untracked() {
                    page.new_milestone().set(NewMilestoneDraft::default());
                }
            }
            MilestoneMsg::Create => {
                let draft = page.new_milestone().get_untracked();
                if draft.creating || draft.title.trim().is_empty() {
                    return Ok(());
                }
                page.new_milestone().creating().set(true);
                self.create_milestone(window_id, cx, context, store, draft)?
            }
            MilestoneMsg::Created(milestone) => {
                page.new_milestone().creating().set(false);
                let Some(milestone) = milestone else {
                    return Ok(());
                };
                let hidden = !page.new_milestone_open().get_untracked();
                page.new_milestone_open().set(false);
                page.new_milestone().set(NewMilestoneDraft::default());
                let id = milestone.id.as_str().to_owned();
                let title = milestone.title.clone();
                put_milestone(store, *milestone);
                if hidden {
                    // The user went on to something else meanwhile.
                    self.show_toast(store, "success", format!("已创建里程碑“{title}”"));
                } else {
                    show_project_view(store, ProjectPageView::Milestones);
                    page.selected_milestone().set(id);
                }
                self.load_tasks(window_id, cx, context)?;
            }
            MilestoneMsg::SplitIntoTasks(id) => {
                self.talk_about_milestone(window_id, cx, context, store, &id, milestone_prompt)?
            }
            MilestoneMsg::ExplainProgress(id) => {
                let prompt = |milestone: &_, _: &[_]| milestone_note_prompt(milestone);
                self.talk_about_milestone(window_id, cx, context, store, &id, prompt)?
            }
        }
        Ok(())
    }

    /// Opens a new conversation with what `prompt` makes of the milestone and the tasks of the
    /// project in the composer.
    fn talk_about_milestone(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        id: &str,
        prompt: impl FnOnce(&ProductMilestone, &[ProductTask]) -> String + Send + 'static,
    ) -> Result<(), DesktopError> {
        let Some(milestone) = milestone_untracked(store, id) else {
            return Ok(());
        };
        let page = store.project_page();
        // Text that is still on its way to the store belongs to it as well.
        let milestone = page.milestone_drafts().with(|drafts| match drafts.get(id) {
            Some(draft) => draft.applied_to(milestone.clone()),
            None => milestone.clone(),
        });
        let tasks = page.tasks().get_untracked();
        self.open_new_conversation(window_id, cx, context, store, id, move |harness| {
            let project = milestone.project_id.clone();
            let created = create_conversation(harness, &project, &milestone.title, |_| Ok(()))?;
            Ok((project, created, prompt(&milestone, &tasks)))
        })
    }

    fn change_milestone(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        id: &str,
        change: MilestoneChange,
    ) -> Result<(), DesktopError> {
        let store = self.windows.get(&window_id).map(|session| session.store);
        match store.and_then(|store| milestone_untracked(store, id)) {
            Some(seen) => self.run_milestone_change(window_id, cx, context, seen, change, None),
            None => Ok(()),
        }
    }

    pub(in crate::app) fn run_milestone_change(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        seen: ProductMilestone,
        change: MilestoneChange,
        typed: Option<(MilestoneField, String)>,
    ) -> Result<(), DesktopError> {
        let saving = typed.clone().map(|(field, text)| {
            self.project_page.saves += 1;
            let slot = (window_id, seen.id.as_str().to_owned(), field);
            let save = self.project_page.saves;
            let saving = &mut self.project_page.saving_milestones;
            saving.insert(slot.clone(), (save, text));
            (slot, save)
        });
        let harness = self.harness_arc();
        let log = self.project_page.own.clone();
        // In one row with the changes of tasks, whose milestones these are.
        let key = TaskKey::project(seen.project_id.as_str(), "tasks.change");
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let service = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                Arc::clone(harness.product_service())
            };
            let (before, result) = log.apply_to_milestone(window_id, &service, seen, &change);
            TaskOutcome::done(MilestoneMsg::ChangeDone(Box::new(MilestoneChangeDone {
                id: before.id.as_str().to_owned(),
                change,
                typed,
                own: log.of(window_id),
                before: Box::new(before),
                result,
            })))
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            let Some((slot, save)) = saving else {
                return;
            };
            let saving = &mut app.project_page.saving_milestones;
            if saving.get(&slot).is_some_and(|(last, _)| *last == save) {
                saving.remove(&slot);
            }
            if !shown && let Some(session) = app.windows.get(&window_id) {
                edit_milestone_draft(session.store, &slot.1, |draft| draft.unsaved = true);
            }
        })
    }

    fn save_milestone_field(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        id: &str,
        field: MilestoneField,
    ) -> Result<(), DesktopError> {
        let drafts = store.project_page().milestone_drafts().get_untracked();
        let (Some(draft), Some(current)) = (drafts.get(id), milestone_untracked(store, id)) else {
            return Ok(());
        };
        let Some(typed) = draft.text(field).map(|text| text.trim().to_owned()) else {
            return Ok(());
        };
        let slot = (window_id, id.to_owned(), field);
        let sent = self.project_page.saving_milestones.get(&slot);
        if sent.is_some_and(|(_, text)| *text == typed) {
            return Ok(());
        }
        let change = match sent {
            // The milestone does not say yet what it will when this one's turn comes.
            Some(_) => draft.change_to(field),
            None => draft.change_for(field),
        };
        let Some(change) = change else {
            edit_milestone_draft(store, id, |draft| draft.set_text(field, None));
            settle_milestone_draft(store, id, &OwnChanges::new());
            return Ok(());
        };
        if draft.conflicts_with(&current) {
            // The user decides first.
            return Ok(());
        }
        let seen = draft.base.clone();
        self.run_milestone_change(window_id, cx, context, seen, change, Some((field, typed)))
    }

    /// Saves what was typed for a milestone, except what already failed or needs a decision.
    fn save_typed_milestone(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        id: &str,
    ) -> Result<(), DesktopError> {
        let drafts = store.project_page().milestone_drafts().get_untracked();
        let Some(draft) = drafts.get(id).filter(|draft| !draft.unsaved) else {
            return Ok(());
        };
        for field in draft.typed() {
            self.save_milestone_field(window_id, cx, context, store, id, field)?;
        }
        Ok(())
    }

    pub(super) fn save_all_typed_milestones(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
    ) {
        let drafts = store.project_page().milestone_drafts().get_untracked();
        for id in drafts.keys() {
            if let Err(error) = self.save_typed_milestone(window_id, cx, None, store, id) {
                self.record_error_status(window_id, cx, &error);
            }
        }
    }

    fn show_milestone_change(&mut self, store: Store<WorkbenchStore>, done: MilestoneChangeDone) {
        let page = store.project_page();
        let id = done.id.as_str();
        if !matches!(done.result, MilestoneChangeResult::Saved(_)) {
            page.refusals().update(|count| *count += 1);
        }
        match done.result {
            MilestoneChangeResult::Saved(milestone) => {
                if let Some((field, saved)) = &done.typed {
                    edit_milestone_draft(store, id, |draft| {
                        if draft.text(*field).is_some_and(|text| text.trim() == saved) {
                            draft.set_text(*field, None);
                        }
                    });
                }
                edit_milestone_draft(store, id, |draft| draft.follow(&done.before, &milestone));
                put_milestone(store, *milestone);
                settle_milestone_draft(store, id, &done.own);
            }
            MilestoneChangeResult::Deleted => {
                page.milestones()
                    .update(|milestones| milestones.retain(|one| one.id.as_str() != id));
                page.milestone_drafts().update(|drafts| {
                    drafts.remove(id);
                });
                if page.selected_milestone().get_untracked() == id {
                    page.selected_milestone().set(String::new());
                }
                self.show_toast(store, "success", "已删除里程碑");
            }
            MilestoneChangeResult::Late(current) => {
                if done.typed.is_none() {
                    page.milestone_drafts().update(|drafts| {
                        let draft = drafts
                            .entry(id.to_owned())
                            .or_insert_with(|| MilestoneDraft::of(&done.before));
                        if !draft.refused.contains(&done.change) {
                            draft.refused.push(done.change);
                        }
                    });
                }
                put_milestone(store, *current);
            }
            MilestoneChangeResult::Unfinished => page.complete_early().set(Some(id.to_owned())),
            MilestoneChangeResult::Refused(message) => {
                if done.typed.is_some() {
                    edit_milestone_draft(store, id, |draft| draft.unsaved = true);
                }
                self.show_toast(store, "error", message)
            }
        }
    }

    fn create_milestone(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        draft: NewMilestoneDraft,
    ) -> Result<(), DesktopError> {
        let project = ProjectId::new(store.project_page().project_id().get_untracked())
            .map_err(HarnessError::from)?;
        let key = TaskKey::project(project.as_str(), "tasks.change");
        let mut new = NewMilestone::new(project, draft.title);
        new.description = Some(draft.description);
        new.start_date = draft.start_date;
        new.due_date = draft.due_date;
        let harness = self.harness_arc();
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let service = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                Arc::clone(harness.product_service())
            };
            let created = user_command()
                .map_err(CommandError::from)
                .and_then(|meta| service.execute(&meta, &ProductCommand::CreateMilestone(new)));
            match created {
                Ok(outcome) => {
                    let milestone = outcome.milestone().cloned().map(Box::new);
                    TaskOutcome::done(MilestoneMsg::Created(milestone))
                }
                Err(error) => TaskOutcome::done(MilestoneMsg::Created(None)).with(
                    ProjectPageMsg::Refused(String::from(match error {
                        CommandError::Product(ProductError::InvalidState { .. }) => {
                            "项目已归档，不能新建里程碑"
                        }
                        _ => "没有创建成功，请重试",
                    })),
                ),
            }
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            if !shown && let Some(session) = app.windows.get(&window_id) {
                let draft = session.store.project_page().new_milestone();
                draft.creating().set(false);
            }
        })
    }
}
