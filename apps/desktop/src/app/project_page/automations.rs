//! The automations of the projects: reading them, the user's changes and their runs.

use std::collections::{BTreeMap, HashSet};
use std::sync::RwLock;
use std::sync::atomic::Ordering;

use lilia_contracts::{ProductWorkflowRun, StepWait, TaskId, WorkflowRunId};
use lilia_harness::{
    AutomationRunRecord, AutomationRunStatus, AutomationSpec, LiliaPermissionMode,
    ProductWorkflowRunStatus, RunView, SaveAutomationInput,
};
use lilia_product::workflow::{RunDecision, run_cost};
use lilia_product::{TaskName, visible_line};
use nana_ui::runtime::view::untrack;

use super::*;
use crate::app::{DOUBLE_CLICK, next_automation_wakeup};
use crate::messages::{AutomationMsg, AutomationsLoaded, RunChange, RunNotice};
use crate::panels::project_page::bring_into_view;
use crate::store::{
    AutomationDraft, AutomationDraftStoreFields, AutomationsStoreStoreFields, ConversationRow,
    DraftField, FirstChange, SentDraft, attempt_key, changed_since_opened, chosen_agents,
    current_step, current_unix_ms, find_automation, find_run, has_same_settings, homeless,
    is_deleted, is_edited, is_on_after_save, is_unfinished, merge_changes, open_run,
    parse_cost_limit_cents, run_error_text, run_of_attempt, show_automation, show_run,
    step_of_attempt, take_permission_of_conversation,
};
use crate::target_ids;

const GONE: &str = "自动化已不存在";
/// How many runs a notification names.
const NAMED_RUNS: usize = 3;
/// How many runs of each workflow can be looked at.
const KEPT_RUNS: usize = 200;

/// All changes of automations go in one row.
pub(super) fn change_key() -> TaskKey {
    TaskKey::project("automations", "automations.change")
}

/// Saves what the user entered. `seen` is what was saved before as far as the user knows, and
/// `of_conversation` what it may do in the conversation where it goes on.
fn save(
    harness: &LiliaHarnessRuntime,
    mut input: SaveAutomationInput,
    timezone: Option<&str>,
    seen: Option<&AutomationSpec>,
    of_conversation: Option<LiliaPermissionMode>,
) -> Result<AutomationSpec, String> {
    let failed = |_| String::from(SAVE_FAILED);
    if let Some(project) = &input.project_id {
        let id = ProjectId::new(project).map_err(|_| SAVE_FAILED)?;
        match harness.product_store().get_project(&id) {
            Ok(_) => {}
            Err(ProductError::NotFound { .. }) => {
                return Err("所选的项目已被删除，请选择别的项目".into());
            }
            Err(_) => return Err(SAVE_FAILED.into()),
        }
    }
    if let Some(id) = &input.id {
        let saved = harness.get_automation(id).map_err(failed)?;
        let saved = saved.ok_or(GONE)?;
        if seen.is_some_and(|seen| !has_same_settings(seen, &saved)) {
            return Err("这个自动化刚刚在别处修改过，请查看后再保存".into());
        }
        input.enabled = is_on_after_save(&saved, input.once_at_ms, current_unix_ms() as u64);
        // A conversation of another project is not where the automation is to work now.
        input.conversation_id = saved.conversation_id.filter(|id| {
            let conversation = ConversationId::new(id)
                .ok()
                .and_then(|id| harness.product_store().get_conversation(&id).ok());
            conversation.is_some_and(|conversation| {
                let project = input.project_id.as_deref();
                project.is_none_or(|project| project == conversation.project_id.as_str())
            })
        });
        if input.steps.is_empty() && input.conversation_id.is_none() {
            input.permission_mode = input.permission_mode.or(of_conversation);
        }
    }
    harness
        .automation_service()
        .save_automation_with_timezone(input, timezone)
        .map_err(|error| refusal(&error, SAVE_FAILED))
}

/// Why a change was refused. Only what is written for the user is said.
pub(super) fn refusal(error: &HarnessError, otherwise: &str) -> String {
    let said = error.user_message();
    if said.starts_with(|first: char| !first.is_ascii()) {
        said
    } else {
        otherwise.to_owned()
    }
}

fn name_of(run: &RunView) -> String {
    match &run.task {
        Some(task) => format!("{}：{}", run.name, task.title),
        None => run.name.clone(),
    }
}

/// What to tell of runs that ended or wait. `None` if there is nothing to say.
fn notice_of(runs: &[RunView]) -> Option<RunNotice> {
    let said = |run: &RunView| {
        let name = name_of(run);
        match run.status {
            ProductWorkflowRunStatus::Completed => Some((false, format!("“{name}”已完成"))),
            ProductWorkflowRunStatus::Failed => {
                let attempt = current_step(run).map(|(_, attempt)| attempt);
                let error = attempt.and_then(|attempt| attempt.error.as_deref());
                let error = run_error_text(error.unwrap_or_default());
                Some((true, format!("“{name}”运行失败：{error}")))
            }
            ProductWorkflowRunStatus::Waiting => {
                let is_for_user = current_step(run)
                    .and_then(|(_, attempt)| attempt.waits_for)
                    .is_none_or(StepWait::is_for_user);
                is_for_user.then(|| (true, format!("“{name}”在等你处理")))
            }
            ProductWorkflowRunStatus::Interrupted => Some((true, format!("“{name}”中断了"))),
            // The user stopped it, or it goes on.
            ProductWorkflowRunStatus::Cancelled
            | ProductWorkflowRunStatus::Skipped
            | ProductWorkflowRunStatus::Queued
            | ProductWorkflowRunStatus::Running => None,
        }
    };
    let said: Vec<(bool, String)> = runs.iter().filter_map(said).collect();
    let needs_user = said.iter().any(|(needs_user, _)| *needs_user);
    let mut lines: Vec<&str> = said
        .iter()
        .filter(|(needs, _)| *needs == needs_user)
        .map(|(_, line)| line.as_str())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let rest = lines.len().saturating_sub(NAMED_RUNS);
    lines.truncate(NAMED_RUNS);
    let mut body = lines.join("\n");
    if rest > 0 {
        body.push_str(&format!("\n还有 {rest} 个"));
    }
    Some(RunNotice {
        title: if needs_user {
            "自动化需要处理"
        } else {
            "自动化已完成"
        },
        body,
        needs_user,
    })
}

impl LiliaDesktopApp {
    pub(super) fn handle_automation_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        message: AutomationMsg,
    ) -> Result<(), DesktopError> {
        let page = store.project_page();
        let automations = page.automations();
        match message {
            AutomationMsg::Reload => self.load_automations(window_id, cx, context)?,
            AutomationMsg::Loaded(None) => {
                automations.failed().set(true);
                let_decide_again(store);
            }
            AutomationMsg::Loaded(Some(mut loaded)) => {
                // Some may be deleted since the list was read.
                let rows = store.shell().conversations();
                let new = &mut loaded.conversations;
                rows.with(|rows| new.retain(|new| rows.iter().all(|row| row.id != new.id)));
                if !new.is_empty() {
                    let existing = self.harness_read().list_conversations()?;
                    new.retain(|new| existing.iter().any(|one| one.id.as_str() == new.id));
                }
                self.read_permission_of_conversations(store);
                if let Some(said) = show_loaded(store, loaded) {
                    self.show_toast(store, "info", said);
                }
            }
            AutomationMsg::Select(id) => {
                show_project_view(store, ProjectPageView::Automations);
                show_automation(store, id);
            }
            AutomationMsg::ShowRun(id) => {
                show_project_view(store, ProjectPageView::Automations);
                show_run(store, id);
            }
            AutomationMsg::OpenNew => {
                let draft = AutomationDraft::new_in(page.project_id().get_untracked());
                let kept = automations.kept_drafts().with(|kept| {
                    let mut kept = kept.iter();
                    let kept =
                        kept.find(|(_, one)| one.id.is_empty() && one.begun_in == draft.begun_in);
                    kept.map(|(key, draft)| (key.clone(), draft.clone()))
                });
                let (key, draft) = kept.unwrap_or_else(|| (draft.key(), draft));
                open_editor(store, &key, draft);
            }
            AutomationMsg::Edit(id) => {
                let kept = automations
                    .kept_drafts()
                    .with(|kept| kept.get(&id).cloned());
                let saved = untrack(|| find_automation(store, &id));
                if let Some(draft) = kept.or_else(|| saved.as_ref().map(AutomationDraft::of)) {
                    open_editor(store, &id, draft);
                    self.read_permission_of_conversations(store);
                    take_permission_of_conversation(store);
                }
            }
            AutomationMsg::HideEditor => {
                let mut draft = automations.draft().get_untracked();
                if draft.saving.is_some() || is_edited(&draft) {
                    if draft.saving.is_none() && untrack(|| is_deleted(store, &draft)) {
                        draft = draft.as_new(page.project_id().get_untracked());
                    }
                    automations
                        .kept_drafts()
                        .update(|kept| keep_draft(kept, draft));
                }
                automations.editor_open().set(false);
            }
            AutomationMsg::CancelEditor => automations.editor_open().set(false),
            AutomationMsg::StepsChanged => {
                automations.revealed_step().set(String::new());
                self.read_permission_of_conversations(store);
                take_permission_of_conversation(store);
            }
            AutomationMsg::Save => {
                let mut draft = automations.draft().get_untracked();
                let shown_at = automations.shown_first_at().get_untracked();
                let was_seen = shown_at.is_none_or(|at| at.elapsed() >= DOUBLE_CLICK);
                if draft.saving.is_some() || !was_seen {
                    return Ok(());
                }
                if let Some(saved) = untrack(|| changed_since_opened(store, &draft)) {
                    let shown = draft;
                    if let Ok(merged) = shown.onto(&saved) {
                        automations.draft().set(merged);
                        self.read_permission_of_conversations(store);
                        take_permission_of_conversation(store);
                        draft = automations.draft().get_untracked();
                        if !draft.shows_same(&shown) {
                            let changes = merge_changes(&shown, &draft);
                            if let Some(first) = &changes.first {
                                self.show_change(window_id, cx, store, first);
                            }
                            automations.shown_first_at().set(Some(Instant::now()));
                            let said = changes.said;
                            let said = format!("别处的修改已合并：{said}。请查看后再保存");
                            self.show_toast(store, "warning", said);
                            return Ok(());
                        }
                    } else {
                        // Nothing enters it that was not shown.
                        draft = shown.as_new(page.project_id().get_untracked());
                        automations.draft().set(draft.clone());
                    }
                }
                self.save_automation(window_id, cx, context, store, draft)?;
            }
            AutomationMsg::Saved { number, saved } => {
                let Some(saved) = saved else {
                    keep_unsaved(store, number);
                    return self.load_automations(window_id, cx, context);
                };
                // It can be edited again before the list is read.
                automations.all().update(|all| {
                    match all.iter_mut().find(|one| one.id == saved.id) {
                        Some(one) => one.clone_from(&saved),
                        None => all.push((*saved).clone()),
                    }
                });
                let draft = automations.draft().get_untracked();
                let is_open =
                    automations.editor_open().get_untracked() && is_sent_as(&draft, number);
                let hidden = !is_open;
                let mut has_more = false;
                if is_open {
                    has_more = is_edited(&draft);
                    if has_more {
                        automations.draft().set(draft.after_save(&saved));
                    } else {
                        automations.editor_open().set(false);
                    }
                }
                automations.kept_drafts().update(|kept| {
                    let key = kept.iter().find(|(_, draft)| is_sent_as(draft, number));
                    let key = key.map(|(key, _)| key.clone());
                    if let Some(draft) = key.and_then(|key| kept.remove(&key))
                        && is_edited(&draft)
                    {
                        has_more = true;
                        kept.insert(saved.id.clone(), draft.after_save(&saved));
                    }
                });
                let is_here = untrack(|| {
                    saved.project_id.as_deref() == Some(page.project_id().get().as_str())
                        || homeless(store, &saved).is_some()
                });
                if !is_here {
                    show_automation(store, String::new());
                }
                if has_more {
                    let said = "已保存，之后的修改还没有保存";
                    self.show_toast(store, "info", said);
                } else if hidden || !is_here {
                    let said = format!("已保存自动化“{}”", saved.name);
                    self.show_toast(store, "success", said);
                } else {
                    show_project_view(store, ProjectPageView::Automations);
                    show_automation(store, saved.id.clone());
                }
                self.automations_changed(window_id, cx, context)?;
            }
            AutomationMsg::SetEnabled { id, enabled } => {
                self.change_automation(window_id, cx, context, move |harness| {
                    match harness.toggle_automation(&id, enabled) {
                        Err(HarnessError::Storage(ProductError::NotFound { .. })) => {
                            Err(HarnessError::Agent(GONE.into()))
                        }
                        changed => changed.map(drop),
                    }
                })?
            }
            AutomationMsg::Delete(id) => {
                let is_running = untrack(|| open_run(store, &id)).is_some();
                let action = PendingConfirmAction::DeleteAutomation { id, is_running };
                self.request_confirm(window_id, cx, action)?
            }
            AutomationMsg::Changed => self.automations_changed(window_id, cx, context)?,
            AutomationMsg::Run(id) => self.run_automation(window_id, cx, context, store, id)?,
            AutomationMsg::RunFinished { id, name, result } => {
                automations.starting().update(|starting| {
                    starting.remove(&id);
                });
                match result {
                    // Another turn took the conversation first.
                    Ok(Some(run)) if run.run_status == AutomationRunStatus::Queued => {
                        let said = format!("“{name}”会在它所用的会话空闲后开始");
                        self.show_toast(store, "info", said);
                    }
                    Ok(run) => {
                        let ended = run.into_iter().map(|run| run.run_id).collect();
                        self.tell_of_runs(window_id, cx, context, ended)?;
                    }
                    Err(error) => {
                        let said = format!("“{name}”没有运行：{}", run_error_text(&error));
                        self.show_toast(store, "warning", said);
                    }
                }
                self.automations_changed(window_id, cx, context)?;
            }
            AutomationMsg::Stop(id) => {
                let run = untrack(|| find_run(store, &id));
                if run.is_some_and(|run| run.steps.len() > 1) {
                    self.request_confirm(window_id, cx, PendingConfirmAction::EndRun(id))?;
                } else {
                    self.end_run(window_id, cx, context, id)?;
                }
            }
            AutomationMsg::Decide {
                run,
                step,
                attempt,
                decision,
            } => self.decide_run(window_id, cx, context, run, (step, attempt), decision)?,
            AutomationMsg::SetLimit { run, resume } => {
                let typed = automations
                    .limits()
                    .with(|limits| limits.get(&run).cloned());
                let Some(Ok(cents)) = typed.as_deref().map(parse_cost_limit_cents) else {
                    return Ok(());
                };
                let stored = match resume {
                    Some(_) => RunChange::GoesOn,
                    None => RunChange::LimitSet,
                };
                self.change_run(window_id, cx, context, run, stored, move |harness, id| {
                    let executor = harness.turn_executor();
                    executor.set_run_cost_limit(id, cents)?;
                    if let Some((step, attempt)) = resume {
                        executor.decide_run(id, &step, attempt, &RunDecision::Retry)?;
                    }
                    Ok(())
                })?
            }
            AutomationMsg::RunChanged { run, change } => {
                automations.recorded().update(|recorded| {
                    recorded.insert(run.clone());
                });
                if change != RunChange::Refused {
                    automations.limits().update(|limits| {
                        limits.remove(&run);
                    });
                }
                if matches!(change, RunChange::Ended | RunChange::GoesOn) {
                    automations
                        .comments()
                        .update(|comments| comments.retain(|key, _| run_of_attempt(key) != run));
                }
                self.automations_changed(window_id, cx, context)?;
                if change == RunChange::GoesOn {
                    self.go_on_with_run(window_id, cx, context, store, run)?;
                }
            }
            AutomationMsg::RunPaused(id) => {
                self.tell_of_runs(window_id, cx, context, vec![id])?;
                self.automations_changed(window_id, cx, context)?;
            }
            AutomationMsg::Tell(notice) => {
                let tone = if notice.needs_user { "warning" } else { "info" };
                self.show_toast(store, tone, notice.body.clone());
                if !self.is_in_front() {
                    let title = format!("LiliaCode {}", notice.title);
                    let _ = lilia_platform::send_desktop_notification(&title, &notice.body);
                }
            }
            AutomationMsg::RunSeen => {
                self.automations_changed(window_id, cx, context)?;
                self.tell_other_windows(window_id, || ProjectPageMsg::RefreshOverview.into());
                self.refresh_overview(window_id, cx, context, store)?;
            }
            AutomationMsg::OpenConversation(id) => {
                self.open_automation_conversation(window_id, cx, context, store, &id)?
            }
            AutomationMsg::TickCompleted { runs, error } => {
                if let Some(error) = error {
                    let said = format!("自动化没有运行：{}", run_error_text(&error));
                    self.show_toast(store, "warning", said);
                }
                let runs: Vec<_> = runs.into_iter().map(|run| run.run_id).collect();
                self.tell_of_runs(window_id, cx, context, runs)?;
                self.automations_changed(window_id, cx, context)?;
            }
        }
        Ok(())
    }

    /// Plans the next run and shows the automations again in all windows.
    pub(in crate::app) fn automations_changed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.tell_of_changed_automations(window_id);
        self.load_automations(window_id, cx, context)
    }

    fn tell_of_changed_automations(&mut self, window_id: WindowId) {
        self.refresh_automation_scheduler();
        self.tell_other_windows(window_id, || AutomationMsg::Reload.into());
    }

    pub(in crate::app) fn load_automations(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let page = session.store.project_page();
        let project = page.project_id().get_untracked();
        let known = page.automations().runs().get_untracked();
        let harness = self.harness_arc();
        let key = TaskKey::window(window_id, "automations.load");
        let task = Task::new(window_id, key, Policy::ReplacePrevious, move |_| {
            TaskOutcome::done(AutomationMsg::Loaded(
                read_automations(&harness, project, known).ok(),
            ))
        });
        self.run_task(cx, context, task)
    }

    /// The conversation of a step is there only after the step began.
    pub(in crate::app) fn follow_automation_runs(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let store = self.windows.get(&window_id).map(|session| session.store);
        let has_any = store.is_some_and(|store| {
            let runs = store.project_page().automations().runs();
            untrack(|| runs.with(|runs| runs.iter().any(is_unfinished)))
        });
        if has_any {
            self.load_automations(window_id, cx, context)?;
        }
        Ok(())
    }

    fn save_automation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        draft: AutomationDraft,
    ) -> Result<(), DesktopError> {
        let mut stored = draft.clone();
        if untrack(|| is_deleted(store, &draft)) {
            stored.id = String::new();
            stored.shares_conversation = false;
        }
        let Some((input, timezone)) = stored.stored() else {
            return Ok(());
        };
        let automations = store.project_page().automations();
        automations.saves().update(|saves| *saves += 1);
        let number = automations.saves().get_untracked();
        let seen = draft.opened_from.clone();
        let of_conversation = draft.conversation_permission;
        let sent = SentDraft { number, draft };
        automations.draft().saving().set(Some(Arc::new(sent)));
        let harness = self.harness_arc();
        let work = Task::new(window_id, change_key(), Policy::Queue, move |_| {
            let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
            match save(
                &harness,
                input,
                timezone.as_deref(),
                seen.as_ref(),
                of_conversation,
            ) {
                Ok(saved) => {
                    let saved = Some(Box::new(saved));
                    TaskOutcome::done(AutomationMsg::Saved { number, saved })
                }
                Err(message) => {
                    let saved = None;
                    TaskOutcome::done(ProjectPageMsg::Refused(message))
                        .with(AutomationMsg::Saved { number, saved })
                }
            }
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            if shown {
                return;
            }
            if let Some(session) = app.windows.get(&window_id) {
                keep_unsaved(session.store, number);
            }
            app.tell_of_changed_automations(window_id);
        })
    }

    /// Reads what the automations in the editor and in kept drafts may do in their conversations.
    pub(in crate::app) fn read_permission_of_conversations(&self, store: Store<WorkbenchStore>) {
        let harness = self.harness_read();
        // What is known of a deleted conversation stays.
        let present = |draft: &AutomationDraft| {
            let saved = draft.opened_from.as_ref()?;
            let id = ConversationId::new(saved.conversation_id.as_ref()?).ok()?;
            harness.product_store().get_conversation(&id).ok()?;
            Some(if harness.is_conversation_plan_mode(&id) {
                LiliaPermissionMode::ReadOnly
            } else {
                harness.conversation_lilia_permission_mode(&id)
            })
        };
        let automations = store.project_page().automations();
        let draft = automations.draft();
        // What the steps took from it does not change with it.
        if !draft.took_permission().get_untracked()
            && let Some(mode) = untrack(|| draft.with(present))
        {
            draft.conversation_permission().set(Some(mode));
        }
        automations.kept_drafts().update(|kept| {
            for draft in kept.values_mut().filter(|draft| !draft.took_permission) {
                draft.conversation_permission = present(draft).or(draft.conversation_permission);
            }
        });
    }

    /// Brings what a merge changed into view.
    fn show_change(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        change: &FirstChange,
    ) {
        let automations = store.project_page().automations();
        let field = match change {
            FirstChange::Step(step) => {
                automations.draft().open_step().set(step.clone());
                automations.revealed_step().set(step.clone());
                return;
            }
            FirstChange::BesideStep(step) => {
                automations.revealed_step().set(step.clone());
                return;
            }
            FirstChange::Field(field) => *field,
        };
        let target = match field {
            DraftField::Name => target_ids::AUTOMATION_NAME,
            DraftField::Time | DraftField::IsOn => target_ids::AUTOMATION_RHYTHM,
            DraftField::Missed => target_ids::AUTOMATION_MISSED,
            DraftField::CostLimit => target_ids::AUTOMATION_COST_LIMIT,
            DraftField::Project => target_ids::AUTOMATION_PROJECT,
            DraftField::Timezone => target_ids::AUTOMATION_TIMEZONE,
        };
        let session = self.windows.get(&window_id);
        let node = session.and_then(|session| session.targets.mounted_node_id(cx.world(), target));
        if let Some(node) = node {
            bring_into_view(cx, node);
        }
    }

    pub(in crate::app) fn delete_automation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: String,
    ) -> Result<(), DesktopError> {
        self.change_automation(window_id, cx, None, move |harness| {
            harness.delete_automation(&id).map(drop)
        })
    }

    fn change_automation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        change: impl FnOnce(&LiliaHarnessRuntime) -> Result<(), HarnessError> + Send + 'static,
    ) -> Result<(), DesktopError> {
        let harness = self.harness_arc();
        let work = Task::new(window_id, change_key(), Policy::Queue, move |_| {
            let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
            match change(&harness) {
                Ok(()) => TaskOutcome::done(AutomationMsg::Changed),
                Err(error) => {
                    let message = refusal(&error, SAVE_FAILED);
                    TaskOutcome::done(ProjectPageMsg::Refused(message)).with(AutomationMsg::Changed)
                }
            }
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            if !shown {
                app.tell_of_changed_automations(window_id);
            }
        })
    }

    fn run_automation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        id: String,
    ) -> Result<(), DesktopError> {
        let automations = store.project_page().automations();
        let Some(name) = untrack(|| find_automation(store, &id)).map(|one| one.name) else {
            return Ok(());
        };
        if automations
            .starting()
            .with(|starting| starting.contains(&id))
        {
            return Ok(());
        }
        automations.starting().update(|starting| {
            starting.insert(id.clone());
        });
        let executor = self.harness_read().turn_executor();
        let work = move || {
            let result = match executor.run_automation_now(&id) {
                Ok(run) => Ok(Some(Box::new(run))),
                Err(HarnessError::Cancelled { .. }) => Ok(None),
                Err(error) => Err(refusal(&error, &error.to_string())),
            };
            AutomationMsg::RunFinished { id, name, result }
        };
        match self.dispatch_context_for(window_id, context) {
            Some(context) => {
                std::thread::spawn(move || context.dispatch(work().into()));
                Ok(())
            }
            None => self.handle_automation_message(window_id, cx, None, store, work()),
        }
    }

    /// Does the work of a run that somebody decided about or started, until it ends or waits.
    pub(super) fn go_on_with_run(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        id: String,
    ) -> Result<(), DesktopError> {
        let run = WorkflowRunId::new(&id).map_err(HarnessError::from)?;
        let executor = self.harness_read().turn_executor();
        let work = move || {
            // What went wrong is recorded in the run. If it is not, the scheduler tries again.
            let _ = executor.execute_run(&run);
            AutomationMsg::RunPaused(id)
        };
        match self.dispatch_context_for(window_id, context) {
            Some(context) => {
                std::thread::spawn(move || context.dispatch(work().into()));
                Ok(())
            }
            None => self.handle_automation_message(window_id, cx, None, store, work()),
        }
    }

    fn decide_run(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        run: String,
        (step, attempt): (String, u32),
        decision: RunDecision,
    ) -> Result<(), DesktopError> {
        self.change_run(
            window_id,
            cx,
            context,
            run,
            RunChange::GoesOn,
            move |harness, id| {
                let executor = harness.turn_executor();
                executor.decide_run(id, &step, attempt, &decision).map(drop)
            },
        )
    }

    pub(in crate::app) fn end_run(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        run: String,
    ) -> Result<(), DesktopError> {
        self.change_run(
            window_id,
            cx,
            context,
            run,
            RunChange::Ended,
            |harness, id| harness.turn_executor().cancel_run(id).map(drop),
        )
    }

    /// Records what the user decided about a run. Nothing else can be decided until the run is
    /// shown as it is then.
    fn change_run(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        run: String,
        stored: RunChange,
        change: impl FnOnce(&LiliaHarnessRuntime, &WorkflowRunId) -> Result<(), HarnessError>
        + Send
        + 'static,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let id = WorkflowRunId::new(&run).map_err(HarnessError::from)?;
        let changing = session.store.project_page().automations().changing();
        if changing.with(|changing| changing.contains(&run)) {
            return Ok(());
        }
        changing.update(|changing| {
            changing.insert(run.clone());
        });
        let harness = self.harness_arc();
        let work = Task::new(window_id, change_key(), Policy::Queue, move |_| {
            let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
            match change(&harness, &id) {
                Ok(()) => TaskOutcome::done(AutomationMsg::RunChanged {
                    run,
                    change: stored,
                }),
                Err(error) => {
                    let message = refusal(&error, SAVE_FAILED);
                    let change = RunChange::Refused;
                    TaskOutcome::done(ProjectPageMsg::Refused(message))
                        .with(AutomationMsg::RunChanged { run, change })
                }
            }
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            if !shown {
                // The scheduler goes on with the run.
                app.tell_of_changed_automations(window_id);
            }
        })
    }

    fn open_automation_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let shell = store.shell();
        let project = shell.conversations().with(|rows| {
            let row = rows.iter().find(|row| row.id == conversation_id);
            row.map(|row| row.project_id.clone())
        });
        let Some(project) = project else {
            self.show_toast(store, "error", "会话已被删除");
            return self.load_automations(window_id, cx, context);
        };
        if shell.active_project_id().get_untracked() != project {
            self.show_workspace(store, &project, "");
        }
        self.select_conversation(window_id, cx, conversation_id)?;
        self.select_tab(window_id, cx, WorkbenchTab::Conversation)?;
        Ok(())
    }

    pub(crate) fn refresh_automation_scheduler(&mut self) {
        let wakeup = next_automation_wakeup(&self.harness_read());
        self.timers.automation_tick_at = wakeup;
    }

    /// Runs what is due, if anything is.
    pub(in crate::app) fn run_due_automations(
        &mut self,
        context: &RuntimeProgramContext<DesktopMessage>,
    ) {
        self.refresh_automation_scheduler();
        let due = self.timers.automation_tick_at;
        if due.is_none_or(|due| due > Instant::now()) {
            return;
        }
        // The end of the check says when the next one is.
        self.timers.automation_tick_at = None;
        let in_flight = Arc::clone(&self.timers.automation_tick_in_flight);
        if in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let executor = self.harness_read().turn_executor();
        let context = context.clone();
        std::thread::spawn(move || {
            let report = move |ended: Result<Option<AutomationRunRecord>, HarnessError>| {
                let (runs, error) = match ended {
                    Ok(run) => (run.into_iter().collect(), None),
                    Err(error) => (Vec::new(), Some(error.user_message())),
                };
                context.dispatch(AutomationMsg::TickCompleted { runs, error }.into());
            };
            executor.start_due_automations(report.clone());
            in_flight.store(false, Ordering::Release);
            report(Ok(None));
        });
    }

    fn tell_of_runs(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        ids: Vec<String>,
    ) -> Result<(), DesktopError> {
        if ids.is_empty() {
            return Ok(());
        }
        let harness = self.harness_arc();
        let key = TaskKey::project("automations", "automations.tell");
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
            let view = |id: &String| harness.run_view(&WorkflowRunId::new(id).ok()?).ok()?;
            let runs: Vec<_> = ids.iter().filter_map(view).collect();
            match notice_of(&runs) {
                Some(notice) => TaskOutcome::done(AutomationMsg::Tell(notice)),
                None => TaskOutcome::default(),
            }
        });
        self.run_task(cx, context, work.only_reads(true))
    }
}

fn is_sent_as(draft: &AutomationDraft, number: u64) -> bool {
    let sent = draft.saving.as_ref();
    sent.is_some_and(|sent| sent.number == number)
}

/// The draft that was sent with this `number` can be saved again.
fn keep_unsaved(store: Store<WorkbenchStore>, number: u64) {
    let automations = store.project_page().automations();
    if automations.draft().with(|draft| is_sent_as(draft, number)) {
        automations.draft().saving().set(None);
    }
    automations.kept_drafts().update(|kept| {
        for draft in kept.values_mut().filter(|one| is_sent_as(one, number)) {
            draft.saving = None;
        }
    });
}

/// What was recorded about runs is shown, or cannot be.
fn let_decide_again(store: Store<WorkbenchStore>) {
    let automations = store.project_page().automations();
    let recorded = automations.recorded().get_untracked();
    automations
        .changing()
        .update(|changing| changing.retain(|run| !recorded.contains(run)));
    automations.recorded().set(Default::default());
}

/// Keeps `draft` beside another new one of the same project.
fn keep_draft(kept: &mut BTreeMap<String, AutomationDraft>, draft: AutomationDraft) {
    let mut key = draft.key();
    while kept.contains_key(&key) {
        key.push('+');
    }
    kept.insert(key, draft);
}

/// Shows `draft`, which may be kept under `key`.
fn open_editor(store: Store<WorkbenchStore>, key: &str, draft: AutomationDraft) {
    let automations = store.project_page().automations();
    automations.kept_drafts().update(|kept| {
        kept.remove(key);
    });
    automations.draft().set(draft);
    automations.shown_first_at().set(None);
    automations.revealed_step().set(String::new());
    automations.editor_open().set(true);
}

/// Returns what to tell the user of what they were writing.
fn show_loaded(store: Store<WorkbenchStore>, loaded: AutomationsLoaded) -> Option<String> {
    let automations = store.project_page().automations();
    let rows = store.shell().conversations();
    if !loaded.conversations.is_empty() {
        rows.update(|rows| rows.extend(loaded.conversations));
    }
    let change_elsewhere = || {
        let changed = |draft: &AutomationDraft| changed_since_opened(store, draft);
        untrack(|| automations.draft().with(changed))
    };
    let known = change_elsewhere();
    automations.all().set(loaded.automations);
    automations.runs().set(loaded.runs);
    automations.active().set(loaded.active);
    automations.active_in().set(loaded.project);
    automations
        .default_permission()
        .set(loaded.default_permission);
    automations.agent_problems().set(loaded.agent_problems);
    automations.loaded().set(true);
    automations.failed().set(false);
    let exists = |id: &str| untrack(|| find_automation(store, id)).is_some();
    let selected = automations.selected().get_untracked();
    if !selected.is_empty() && !exists(&selected) {
        automations.selected().set(String::new());
    }
    let shown = automations.shown_run().get_untracked();
    if !shown.is_empty() && untrack(|| find_run(store, &shown)).is_none() {
        automations.shown_run().set(String::new());
    }
    let orphans = keep_as_new(store);
    show_saved_in_editor(store);
    let change = change_elsewhere();
    let was_known = |change: &AutomationSpec| {
        let known = known.as_ref();
        known.is_some_and(|known| has_same_settings(known, change))
    };
    if change.is_some_and(|change| !was_known(&change)) {
        automations.shown_first_at().set(Some(Instant::now()));
    }
    take_permission_of_conversation(store);
    let_decide_again(store);
    let runs = automations.runs().get_untracked();
    let waiting: HashSet<String> = runs
        .iter()
        .filter(|run| !run.actions.is_empty())
        .filter_map(|run| {
            let (step, attempt) = current_step(run)?;
            Some(attempt_key(run, step, attempt))
        })
        .collect();
    let changing = automations.changing().get_untracked();
    let mut comments = automations.comments().get_untracked();
    let late: Vec<(String, String)> = comments
        .extract_if(.., |key, _| {
            !waiting.contains(key) && !changing.contains(run_of_attempt(key))
        })
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(key, text)| (step_of_attempt(&key).to_owned(), text))
        .collect();
    automations.comments().set(comments);
    let goes_on = |step: &String| {
        let id = run_of_attempt(step);
        let run = runs.iter().find(|run| run.id.as_str() == id);
        run.is_some_and(|run| is_unfinished(run) || !run.actions.is_empty())
    };
    let is_late = late.iter().any(|(step, _)| goes_on(step));
    automations.late_comments().update(|comments| {
        comments.extend(late);
        comments.retain(|step, _| goes_on(step));
    });
    automations.limits().update(|limits| {
        limits.retain(|id, _| {
            let mut runs = runs.iter();
            runs.any(|run| run.id.as_str() == id && !run.actions.is_empty())
        });
    });
    let late = is_late.then(|| "运行已经继续，意见已留到下次从这一步退回时".to_owned());
    orphans.or(late)
}

/// Kept drafts of automations that were deleted become new ones. Returns what to tell the user.
fn keep_as_new(store: Store<WorkbenchStore>) -> Option<String> {
    let page = store.project_page();
    let kept_drafts = page.automations().kept_drafts();
    let mut kept = kept_drafts.get_untracked();
    let orphans: Vec<AutomationDraft> = kept
        .extract_if(.., |_, draft| {
            draft.saving.is_none() && untrack(|| is_deleted(store, draft))
        })
        .map(|(_, draft)| draft)
        .collect();
    if orphans.is_empty() {
        return None;
    }
    let projects = store.shell().projects().get_untracked();
    let here = page.project_id().get_untracked();
    let mut names = Vec::new();
    let mut is_here = true;
    for draft in orphans.into_iter().filter(is_edited) {
        let has_project = projects.iter().any(|one| one.id == draft.project_id);
        let begun_in = if has_project {
            draft.project_id.clone()
        } else {
            here.clone()
        };
        is_here &= begun_in == here;
        let draft = draft.as_new(begun_in);
        names.push(format!("“{}”", draft.name.trim()));
        keep_draft(&mut kept, draft);
    }
    kept_drafts.set(kept);
    (!names.is_empty()).then(|| {
        let names = names.join("、");
        let at = if is_here { "" } else { "原项目的" };
        format!("{names}已删除，修改已留在{at}“新建自动化”中")
    })
}

/// The editor follows what is saved as long as the user did not change anything there.
fn show_saved_in_editor(store: Store<WorkbenchStore>) {
    let automations = store.project_page().automations();
    let draft = automations.draft().get_untracked();
    let is_own = draft.saving.is_some() || is_edited(&draft);
    if !automations.editor_open().get_untracked() || is_own {
        return;
    }
    if let Some(saved) = untrack(|| changed_since_opened(store, &draft)) {
        automations.draft().set(AutomationDraft::of(&saved));
    }
}

/// The automations, the runs that can be looked at, and which of them are open in `project`.
/// Reads the sessions only of runs that are not over or changed since they were `known`, and lets
/// others change the harness in between.
fn read_automations(
    harness: &RwLock<LiliaHarnessRuntime>,
    project: String,
    known: Vec<RunView>,
) -> Result<AutomationsLoaded, HarnessError> {
    let read = || harness.read().unwrap_or_else(PoisonError::into_inner);
    let (stored, active, mut conversations) = {
        let harness = read();
        let stored = harness.product_store().list_workflow_runs(None)?;
        let active = match ProjectId::new(&project) {
            Ok(id) => harness.open_runs(&id, &stored)?,
            Err(_) => Vec::new(),
        };
        (stored, active, harness.list_conversations()?)
    };
    let exists: HashSet<&str> = conversations.iter().map(|one| one.id.as_str()).collect();
    let mut known: HashMap<String, RunView> = known
        .into_iter()
        .filter(|run| conversations_of(run).all(|id| exists.contains(id)))
        .map(|run| (run.id.as_str().to_owned(), run))
        .collect();
    let mut tasks: HashMap<TaskId, Option<TaskName>> = HashMap::new();
    let mut kept: HashMap<String, usize> = HashMap::new();
    let mut runs = Vec::new();
    for run in stored {
        let kept = kept.entry(run.workflow_id.as_str().to_owned()).or_default();
        *kept += 1;
        if *kept > KEPT_RUNS && !active.contains(&run.id) {
            continue;
        }
        let harness = read();
        // The name of a task can change.
        let task = run.task_id.as_ref().and_then(|id| {
            let name = tasks.entry(id.clone()).or_insert_with(|| {
                let task = harness.product_store().get_task(id).ok()?;
                Some(TaskName {
                    title: visible_line(&task.title),
                    id: task.id,
                })
            });
            name.clone()
        });
        let known = known
            .remove(run.id.as_str())
            .filter(|known| is_over(known, &run) && known.task.is_some() == task.is_some());
        runs.extend(match known {
            Some(known) => Some(RunView { task, ..known }),
            None => harness.run_view(&run.id)?,
        });
    }
    let harness = read();
    let used: HashSet<&str> = runs.iter().flat_map(conversations_of).collect();
    conversations.retain(|one| used.contains(one.id.as_str()));
    let conversations = conversations
        .iter()
        .map(|one| ConversationRow::from_conversation(one, harness.run_states()))
        .collect();
    let automations = harness.list_automations()?;
    let profiles = harness.list_custom_profiles().unwrap_or_default();
    let agents = profiles.into_iter().map(|one| one.name);
    let agents = agents.chain(automations.iter().flat_map(chosen_agents));
    Ok(AutomationsLoaded {
        agent_problems: harness.turn_executor().agent_problems(agents),
        automations,
        default_permission: harness.global_lilia_permission_mode(),
        runs,
        project,
        active: active.iter().map(|id| id.as_str().to_owned()).collect(),
        conversations,
    })
}

/// Whether nothing happens in the run and it is as it was when it was `known`.
fn is_over(known: &RunView, run: &ProductWorkflowRun) -> bool {
    let last = run.steps.last();
    let last = last.map(|last| (last.step_id.as_str(), last.attempt, last.finished_at));
    let shown = current_step(known);
    let shown = shown.map(|(step, last)| (step.step_id.as_str(), last.number, last.finished_at));
    !is_unfinished(known)
        && known.status == run.status
        && known.cost_limit_cents == run.cost_limit_cents
        && known.spent_usd == run_cost(run) as f64 / 1e6
        && shown == last
}

fn conversations_of(run: &RunView) -> impl Iterator<Item = &str> {
    let attempts = run.steps.iter().filter_map(|step| step.attempt.as_ref());
    attempts.filter_map(|attempt| Some(attempt.conversation_id.as_ref()?.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(status: ProductWorkflowRunStatus) -> RunView {
        RunView {
            id: WorkflowRunId::new("run").unwrap(),
            automation_id: None,
            name: "检查".into(),
            project_id: None,
            task: None,
            status,
            started_at: 1,
            finished_at: None,
            steps: Vec::new(),
            spent_usd: 0.0,
            has_unpriced: false,
            cost_limit_cents: None,
            is_task_deleted: false,
            actions: Vec::new(),
        }
    }

    #[test]
    fn the_user_is_told_first_of_runs_that_need_them() {
        let done = ended(ProductWorkflowRunStatus::Completed);
        let failed = ended(ProductWorkflowRunStatus::Failed);
        let stopped = ended(ProductWorkflowRunStatus::Cancelled);
        assert!(notice_of(&[done.clone(), failed]).unwrap().needs_user);
        assert!(!notice_of(&[done, stopped.clone()]).unwrap().needs_user);
        assert!(notice_of(&[stopped]).is_none());
    }
}
