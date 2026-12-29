use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use lilia_contracts::{
    AgentStep, ConditionOutcome, ConditionStep, ConfirmStep, ConversationId, ProductRole,
    StepCondition, StepRetry, StepWait, TaskEvent, WaitStep, WorkflowAction, WorkflowRunId,
    WorkflowStep,
};
use lilia_harness::{
    AttemptView, AutomationRunStatus, AutomationSpec, LiliaPermissionMode,
    ProductWorkflowRunStatus, RunView, SaveAutomationInput, StepKind, StepView,
};
use lilia_product::workflow::{RunAction, RunDecision, WorkflowClock, begin_step};
use mutsuki_agent_adapter_api::ModelGenerateRequest;
use mutsuki_agent_contracts::{AgentRole, ProtocolError, ProtocolErrorClass};
use nana_ui::runtime::SelectChanged;
use serde_json::json;

use super::super::support::tool_call;
use super::*;
use crate::messages::{AutomationMsg, AutomationsLoaded, SettingsMsg};
use crate::store::{
    ArchivedPart, AutomationDraft, AutomationDraftStoreFields, AutomationsStoreStoreFields, Rhythm,
    RunState, ScheduleStoreFields, SettingsStoreStoreFields, active_runs, archived_part,
    automation_agent_problems, automation_permission, find_automation, find_run, is_on_after_save,
    listed_automations, permission_label, run_state, step_permission,
};
use crate::tests::replace_answers::Conversation;

fn hourly(name: &str) -> SaveAutomationInput {
    SaveAutomationInput {
        name: name.into(),
        prompt: "检查依赖".into(),
        interval_secs: 3_600,
        enabled: true,
        ..SaveAutomationInput::default()
    }
}

impl Page {
    fn open_automations() -> Self {
        let mut page = Self::open();
        page.show_tab(ProjectPageView::Automations);
        page
    }

    /// An automation that follows the current project, unless `edit` chooses one.
    fn automation(
        &mut self,
        name: &str,
        edit: impl FnOnce(&mut SaveAutomationInput),
    ) -> AutomationSpec {
        let mut input = hourly(name);
        edit(&mut input);
        let saved = self.with_harness(|harness| harness.save_automation(input).unwrap());
        self.desk.send(AutomationMsg::Changed);
        self.handle_program_messages();
        self.look();
        saved
    }

    /// The user looks at what is shown before they go on.
    fn look(&self) {
        let automations = self.desk.store().project_page().automations();
        automations.shown_first_at().set(None);
    }

    pub(super) fn set_theme(&mut self, theme: ThemeAppearance) {
        let cx = self.desk.document.context_mut();
        cx.set_theme_tokens(builtin_theme_arc(theme)).unwrap();
    }

    fn saved_automations(&self) -> Vec<AutomationSpec> {
        self.with_harness(|harness| harness.list_automations().unwrap())
    }

    fn listed(&self) -> Vec<String> {
        let store = self.desk.store();
        let listed = untrack(|| listed_automations(store));
        listed.into_iter().map(|one| one.name).collect()
    }

    /// Shows `runs` as those of the harness.
    fn show_runs(&mut self, runs: Vec<RunView>) {
        let automations = self.saved_automations();
        let is_active = |run: &&RunView| !run.actions.is_empty();
        let active = runs.iter().filter(is_active);
        let loaded = AutomationsLoaded {
            automations,
            default_permission: self.with_harness(|harness| harness.global_lilia_permission_mode()),
            agent_problems: Default::default(),
            project: self.project.as_str().into(),
            active: active.map(|run| run.id.as_str().to_owned()).collect(),
            runs,
            conversations: Vec::new(),
        };
        self.desk.send(AutomationMsg::Loaded(Some(loaded)));
        self.handle_program_messages();
    }

    pub(super) fn choose(&mut self, target: &str, value: &str) {
        let value = value.into();
        self.desk
            .emit::<nana_ui::runtime::Select, _>(target, SelectChanged { value });
        self.handle_program_messages();
    }

    /// Chooses the entry with this label from those that open below a button.
    fn pick(&mut self, target: &str, label: &str) {
        self.click(target);
        let mut choices = (0..).map(|at| target_ids::choice_target_id(target, at));
        let choice = choices.find(|choice| self.name(choice) == label).unwrap();
        self.click(&choice);
    }

    /// The run the window shows, as it is stored.
    fn shown_run(&self) -> RunView {
        let store = self.desk.store();
        let id = store.project_page().automations().shown_run();
        untrack(|| find_run(store, &id.get())).unwrap()
    }

    /// Starts 实现、审查、测试 for a new task and shows its run.
    fn flow(&mut self) -> ProductTask {
        self.show_tab(ProjectPageView::Tasks);
        let task = self.add("旧调用方改用新入口", |_| {});
        self.select(&task);
        self.start(target_ids::TASK_START_FLOW);
        task
    }

    /// A conversation in the project that is open.
    fn conversation(&mut self, title: &str) -> String {
        let id = self.with_harness(|harness| {
            let project = Some(&self.project);
            harness.create_conversation(project, title).unwrap().id
        });
        self.open_conversation(id.as_str());
        id.as_str().to_owned()
    }

    fn other_project(&mut self) -> String {
        let (project, conversation) = self.with_harness(|harness| {
            let project = harness.create_project("另一个", None).unwrap().id;
            let conversation = harness.create_conversation(Some(&project), "其他");
            (project, conversation.unwrap().id)
        });
        // Showing it makes the window read the projects again.
        self.open_conversation(conversation.as_str());
        project.as_str().to_owned()
    }

    /// Shows the conversation and then this page again.
    fn open_conversation(&mut self, id: &str) {
        let cx = self.desk.document.context_mut();
        let app = &mut self.desk.app;
        app.select_conversation(WindowId::PRIMARY, cx, id).unwrap();
        self.show();
        self.show_tab(ProjectPageView::Automations);
    }

    fn edit(&mut self, automation: &AutomationSpec) {
        self.desk.send(AutomationMsg::Edit(automation.id.clone()));
        self.handle_program_messages();
    }

    /// Sees what was merged, and saves it.
    fn save_merged(&mut self) {
        self.click(target_ids::AUTOMATION_SAVE);
        assert!(self.is_editing());
        self.look();
        self.click(target_ids::AUTOMATION_SAVE);
        assert!(!self.is_editing());
    }

    fn save_agent(&mut self, name: &str, display_name: Option<&str>) {
        self.with_harness(|harness| {
            let mode = lilia_harness::LiliaMode::Standard;
            let mut profile = lilia_harness::LiliaProfileSpec::default_for_mode(mode);
            profile.display_name = display_name.map(str::to_owned);
            harness.save_custom_profile(name, &profile).unwrap();
        });
        self.desk.app.sync_custom_profiles(self.desk.store());
    }

    fn is_editing(&self) -> bool {
        let automations = self.desk.store().project_page().automations();
        automations.editor_open().get_untracked()
    }

    fn select_automation(&mut self, automation: &AutomationSpec) {
        self.click(&target_ids::automation_row_target_id(&automation.id));
    }

    fn fill_editor(&mut self, name: &str) {
        self.click(target_ids::AUTOMATIONS_NEW);
        self.type_into(target_ids::AUTOMATION_NAME, name);
        self.type_into(target_ids::AUTOMATION_PROMPT, "检查依赖");
    }
}

const START: i64 = 1_790_000_000_000 - 3_600_000;

fn step_of(id: &str, name: &str, status: ProductWorkflowRunStatus) -> StepView {
    let is_over = !matches!(
        status,
        ProductWorkflowRunStatus::Running | ProductWorkflowRunStatus::Waiting
    );
    StepView {
        step_id: id.into(),
        name: name.into(),
        kind: StepKind::Agent,
        role: None,
        agent: None,
        attempt: Some(AttemptView {
            number: 1,
            status,
            waits_for: None,
            due_at: None,
            started_at: START,
            finished_at: is_over.then_some(START + 192_000),
            problems: None,
            result: String::new(),
            summary: String::new(),
            error: None,
            comment: None,
            conversation_id: None,
            planned_retry: None,
        }),
    }
}

/// A run of an automation with one step.
fn run_of(
    automation: &AutomationSpec,
    id: &str,
    status: ProductWorkflowRunStatus,
    conversation: Option<&str>,
) -> RunView {
    let mut step = step_of("agent", "代理", status);
    if let Some(attempt) = &mut step.attempt {
        attempt.conversation_id = conversation.map(|id| ConversationId::new(id).unwrap());
    }
    let actions = match status {
        ProductWorkflowRunStatus::Running | ProductWorkflowRunStatus::Waiting => {
            vec![RunAction::End]
        }
        ProductWorkflowRunStatus::Interrupted => {
            vec![RunAction::Retry, RunAction::Skip, RunAction::End]
        }
        _ => Vec::new(),
    };
    RunView {
        id: WorkflowRunId::new(id).unwrap(),
        automation_id: Some(automation.id.clone()),
        name: automation.name.clone(),
        project_id: None,
        task: None,
        is_task_deleted: false,
        status,
        started_at: START,
        finished_at: step.attempt.as_ref().and_then(|one| one.finished_at),
        steps: vec![step],
        spent_usd: 0.0,
        has_unpriced: false,
        cost_limit_cents: automation.cost_limit_cents,
        actions,
    }
}

/// Answers that find nothing wrong, and `other` for those that are there.
fn answers(mut other: Vec<&'static str>) -> Arc<ScriptedAdapter> {
    other.reverse();
    let adapter = ScriptedAdapter::new(Vec::new());
    adapter.set_script(move |_| text(other.pop().unwrap_or("看过了\n结论：没有发现问题")));
    adapter
}

fn agent_of(step: &WorkflowStep) -> &lilia_contracts::AgentStep {
    match &step.action {
        WorkflowAction::Agent(agent) => agent,
        other => panic!("not an agent: {other:?}"),
    }
}

#[test]
fn an_automation_is_made_in_the_tab_and_belongs_to_the_project() {
    let mut page = Page::open_automations();
    page.fill_editor("夜间检查");
    page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::Workdays.label());
    page.type_into(target_ids::AUTOMATION_TIME, "9:30");
    page.type_into(target_ids::AUTOMATION_TIMEZONE, "Asia/Shanghai");
    page.type_into(target_ids::AUTOMATION_COST_LIMIT, "1.50");
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = page.saved_automations();
    assert_eq!(saved.len(), 1);
    let saved = &saved[0];
    assert_eq!(saved.name, "夜间检查");
    assert_eq!(agent_of(&saved.steps[0]).prompt, "检查依赖");
    assert_eq!(saved.cron_expr.as_deref(), Some("30 9 * * 1-5"));
    assert_eq!(saved.timezone.as_deref(), Some("Asia/Shanghai"));
    assert_eq!(saved.cost_limit_cents, Some(150));
    let asks = Some(LiliaPermissionMode::Ask);
    assert_eq!(step_permission(agent_of(&saved.steps[0])), asks);
    assert_eq!(saved.project_id.as_deref(), Some(page.project.as_str()));
    let automations = page.desk.store().project_page().automations();
    assert!(!automations.editor_open().get_untracked());
    assert!(page.is_shown(target_ids::AUTOMATION_RUN_NOW));
    assert!(page.desk.app.automation_tick_deadline().is_some());
}

#[test]
fn an_edit_shows_what_is_saved_and_changes_nothing_else() {
    let mut page = Page::open_automations();
    let other = page.other_project();
    let conversation = page.conversation("巡检");
    let here = page.project.as_str().to_owned();
    let saved = page.automation("巡检", |input| {
        input.cron_expr = Some("0 9 * * *".into());
        input.permission_mode = Some(LiliaPermissionMode::Bypass);
        input.conversation_id = Some(conversation.clone());
        input.project_id = Some(here);
        input.enabled = false;
    });
    page.desk.send(AutomationMsg::Edit(saved.id.clone()));
    page.handle_program_messages();
    let draft = page.desk.store().project_page().automations().draft();
    assert_eq!(draft.schedule().rhythm().get_untracked(), Rhythm::Daily);
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    page.click(target_ids::AUTOMATION_SAVE);
    let changed = &page.saved_automations()[0];
    assert_eq!(changed.name, "每日巡检");
    assert_eq!(changed.cron_expr, saved.cron_expr);
    assert_eq!(changed.permission_mode, saved.permission_mode);
    assert_eq!(changed.conversation_id, Some(conversation));
    assert!(!changed.enabled);
    // In another project it does not go on in that conversation.
    page.desk.send(AutomationMsg::Edit(saved.id.clone()));
    page.handle_program_messages();
    page.choose(target_ids::AUTOMATION_PROJECT, &other);
    page.click(target_ids::AUTOMATION_SAVE);
    let moved = &page.saved_automations()[0];
    assert_eq!(moved.project_id, Some(other));
    assert_eq!(moved.conversation_id, None);
}

#[test]
fn an_edit_does_not_choose_a_project_for_one_that_follows() {
    let mut page = Page::open_automations();
    let other = page.other_project();
    let follows = page.automation("巡检", |_| {});
    assert_eq!(page.listed(), ["巡检"]);
    page.desk.send(AutomationMsg::Edit(follows.id.clone()));
    page.handle_program_messages();
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    page.click(target_ids::AUTOMATION_SAVE);
    assert_eq!(page.saved_automations()[0].project_id, None);
    // Once one is chosen, the others do not show it.
    page.desk.send(AutomationMsg::Edit(follows.id));
    page.handle_program_messages();
    page.choose(target_ids::AUTOMATION_PROJECT, &other);
    page.click(target_ids::AUTOMATION_SAVE);
    assert!(page.listed().is_empty());
    page.desk.send(ProjectPageMsg::Open(other));
    assert_eq!(page.listed(), ["每日巡检"]);
}

#[test]
fn what_cannot_be_saved_is_not_offered() {
    let mut page = Page::open_automations();
    page.fill_editor("巡检");
    let can_save = |page: &mut Page| {
        page.desk.try_click(target_ids::AUTOMATION_SAVE);
        page.handle_program_messages();
        !page.saved_automations().is_empty()
    };
    for (target, wrong, right) in [
        (target_ids::AUTOMATION_TIME, "25:00", "9:00"),
        (target_ids::AUTOMATION_TIMEZONE, "Mars/Base", ""),
        (target_ids::AUTOMATION_COST_LIMIT, "很多", ""),
        (target_ids::AUTOMATION_NAME, " ", "巡检"),
    ] {
        page.type_into(target, wrong);
        assert!(!can_save(&mut page), "{wrong}");
        page.type_into(target, right);
    }
    assert!(can_save(&mut page));
}

#[test]
fn a_closed_editor_keeps_what_was_written_and_cancel_discards_it() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    page.desk.send(AutomationMsg::Edit(saved.id.clone()));
    page.handle_program_messages();
    page.type_into(target_ids::AUTOMATION_NAME, "写了一半");
    page.desk.send(AutomationMsg::HideEditor);
    page.handle_program_messages();
    page.fill_editor("新的");
    page.desk.send(AutomationMsg::HideEditor);
    page.request_close();
    assert!(page.asks());
    page.desk.send(ShellMsg::CancelPendingAction);
    let name = page.desk.store().project_page().automations().draft();
    let name = name.name();
    page.desk.send(AutomationMsg::Edit(saved.id.clone()));
    assert_eq!(name.get_untracked(), "写了一半");
    page.handle_program_messages();
    page.click(target_ids::AUTOMATION_CANCEL);
    page.desk.send(AutomationMsg::Edit(saved.id));
    assert_eq!(name.get_untracked(), "巡检");
    page.desk.send(AutomationMsg::OpenNew);
    assert_eq!(name.get_untracked(), "新的");
}

#[test]
fn an_automation_is_switched_off_and_deleted_after_a_question() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    assert!(page.desk.app.automation_tick_deadline().is_some());
    page.select_automation(&saved);
    page.click(target_ids::AUTOMATION_MENU);
    page.click(target_ids::AUTOMATION_TOGGLE);
    let off = page.saved_automations().remove(0);
    assert!(!off.enabled);
    assert!(page.desk.app.automation_tick_deadline().is_none());
    page.click(target_ids::AUTOMATION_MENU);
    page.click(target_ids::AUTOMATION_DELETE);
    assert!(page.asks());
    assert_eq!(page.saved_automations().len(), 1);
    page.desk.send(ShellMsg::ConfirmPendingAction);
    page.handle_program_messages();
    assert!(page.saved_automations().is_empty());
    assert!(!page.is_shown(target_ids::AUTOMATION_MENU));
}

#[test]
fn a_run_by_hand_shows_its_step_and_opens_its_conversation() {
    let mut page = Page::open_automations();
    let here = page.project.as_str().to_owned();
    let saved = page.automation("巡检", |input| input.project_id = Some(here));
    page.select_automation(&saved);
    page.click(target_ids::AUTOMATION_RUN_NOW);
    let runs = page.desk.store().project_page().automations().runs();
    let run = runs.get_untracked().remove(0);
    assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
    page.click(&target_ids::run_conversation_target_id(
        run.id.as_str(),
        &run.steps[0].step_id,
    ));
    let attempt = run.steps[0].attempt.clone().unwrap();
    let shell = page.desk.store().shell();
    assert_eq!(
        shell.active_conversation_id().get_untracked(),
        attempt.conversation_id.unwrap().as_str()
    );
    assert_eq!(
        shell.active_tab().get_untracked(),
        WorkbenchTab::Conversation
    );
}

#[test]
fn a_run_is_in_progress_until_it_is_over() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    page.select_automation(&saved);
    let running = ProductWorkflowRunStatus::Running;
    page.show_runs(vec![run_of(&saved, "run-1", running, Some("conversation"))]);
    let store = page.desk.store();
    let active = || untrack(|| active_runs(store)).len();
    assert_eq!(active(), 1);
    assert!(page.is_shown(target_ids::AUTOMATION_STOP));
    let completed = ProductWorkflowRunStatus::Completed;
    let run = run_of(&saved, "run-1", completed, Some("conversation"));
    page.show_runs(vec![run]);
    assert_eq!(active(), 0);
    assert!(!page.is_shown(target_ids::AUTOMATION_STOP));
}

#[test]
fn an_interrupted_run_opens_from_the_overview_and_goes_on() {
    let mut page = Page::open_first(&answers(Vec::new()));
    let task = page.add("旧调用方改用新入口", |_| {});
    let run = page.with_harness(|harness| {
        let run = harness.turn_executor().start_task_flow(&task.id, None);
        let run = run.unwrap();
        let clock = WorkflowClock {
            now: START,
            next_minute_of_day: &|_, _| None,
        };
        let store = harness.product_store();
        store
            .transact(|tx| begin_step(tx, &clock, (&run.id, &run.steps[0]), None))
            .unwrap()
            .unwrap()
    });
    let mut page = page.restart();
    page.show_tab(ProjectPageView::Overview);
    page.click(&target_ids::overview_attention_target_id(
        "run",
        run.id.as_str(),
    ));
    assert_eq!(page.tab(), ProjectPageView::Automations);
    let store = page.desk.store();
    let state = |page: &Page| untrack(|| run_state(store, &page.shown_run()));
    assert_eq!(page.shown_run().id, run.id);
    assert_eq!(state(&page), RunState::Interrupted);
    page.click(target_ids::RUN_RETRY);
    // The review of this agent does not say whether it found something.
    assert_eq!(state(&page), RunState::NeedsYou);
    assert!(!page.is_shown(target_ids::RUN_APPROVE));
    page.click(target_ids::RUN_SKIP);
    page.click(target_ids::RUN_SKIP);
    page.click(target_ids::RUN_APPROVE);
    assert_eq!(state(&page), RunState::Succeeded);
}

#[test]
fn a_task_is_done_step_by_step_until_the_user_approves() {
    let adapter = answers(vec!["改好了"]);
    let mut page = Page::open_first(&adapter);
    let task = page.flow();
    assert_eq!(page.tab(), ProjectPageView::Automations);
    let run = page.shown_run();
    assert_eq!(run.task.unwrap().id, task.id);
    // Every step has its own conversation, which the sidebar and the task do not list.
    let conversations: BTreeSet<_> = run.steps[..4]
        .iter()
        .filter_map(|step| step.attempt.clone()?.conversation_id)
        .collect();
    assert_eq!(conversations.len(), 3);
    page.click(target_ids::RUN_TASK);
    assert_eq!(page.tab(), ProjectPageView::Tasks);
    for conversation in &conversations {
        let id = conversation.as_str();
        assert!(!page.is_shown(&target_ids::conversation_target_id(id)));
        assert!(!page.is_shown(&target_ids::task_conversation_target_id(id)));
    }
    page.click(&target_ids::task_run_target_id(run.id.as_str()));
    page.click(&target_ids::run_conversation_target_id(
        run.id.as_str(),
        "review",
    ));
    assert!(
        conversations
            .iter()
            .any(|one| one.as_str() == page.desk.active())
    );
    page.show();
    page.show_tab(ProjectPageView::Automations);

    // Back to the first step, with what the user wants changed.
    page.click(target_ids::RUN_SEND_BACK);
    page.desk.try_click(target_ids::RUN_SEND_COMMENT);
    page.handle_program_messages();
    let attempts = |page: &Page| page.shown_run().steps[0].attempt.clone().unwrap().number;
    assert_eq!(attempts(&page), 1);
    page.type_into(target_ids::RUN_COMMENT, "补上手机端");
    page.click(target_ids::RUN_SEND_COMMENT);
    assert_eq!(attempts(&page), 2);
    let asked = format!("{:?}", adapter.requests());
    assert!(asked.contains("补上手机端"));
    assert!(!page.is_shown(target_ids::RUN_COMMENT));

    page.click(target_ids::RUN_APPROVE);
    let run = page.shown_run();
    assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
    assert!(!page.is_shown(target_ids::AUTOMATION_STOP));
}

#[test]
fn a_review_without_a_clear_result_waits_for_the_user() {
    let mut page = Page::open_first(&answers(vec!["改好了", "大概可以"]));
    page.flow();
    let run = page.shown_run();
    let review = run.steps[1].attempt.clone().unwrap();
    assert_eq!(review.waits_for, Some(StepWait::UnclearResult));
    assert!(run.steps[3].attempt.is_none());
    assert!(!page.is_shown(target_ids::RUN_APPROVE));
    page.click(target_ids::RUN_RETRY);
    let run = page.shown_run();
    assert_eq!(run.steps[1].attempt.clone().unwrap().number, 2);
    assert!(page.is_shown(target_ids::RUN_APPROVE));
}

/// Sends the draft that is shown to be saved and holds that up until the result is dropped.
fn save_later(page: &mut Page) -> (Receiver<DesktopMessage>, Sender<()>) {
    let inbox = page.desk.app.run_in_background();
    let release = page.desk.app.hold_automation_changes();
    page.desk.layout();
    page.click(target_ids::AUTOMATION_SAVE);
    (inbox, release)
}

#[test]
fn a_late_answer_to_saving_leaves_another_editor_alone() {
    let mut page = Page::open_automations();
    let other = page.other_project();
    page.fill_editor("巡检");
    let (inbox, release) = save_later(&mut page);
    page.desk.send(AutomationMsg::HideEditor);
    page.desk.send(ProjectPageMsg::Open(other));
    page.show_tab(ProjectPageView::Automations);
    page.fill_editor("另一个");
    drop(release);
    page.settle(&inbox);
    let automations = page.desk.store().project_page().automations();
    assert!(automations.editor_open().get_untracked());
    assert_eq!(automations.draft().name().get_untracked(), "另一个");
    assert_eq!(page.saved_automations()[0].name, "巡检");
}

#[test]
fn a_closed_editor_keeps_what_could_not_be_saved() {
    let mut page = Page::open_automations();
    page.fill_editor("巡检");
    page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::Once.label());
    let draft = page.desk.store().project_page().automations().draft();
    // In the past, which only saving finds out.
    let day = lilia_contracts::LocalDate::new(2020, 1, 1).unwrap();
    draft.schedule().date().set(Some(day));
    let (inbox, release) = save_later(&mut page);
    page.desk.send(AutomationMsg::HideEditor);
    drop(release);
    page.settle(&inbox);
    assert!(page.saved_automations().is_empty());
    page.click(target_ids::AUTOMATIONS_NEW);
    assert_eq!(draft.name().get_untracked(), "巡检");
    page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::Daily.label());
    page.click(target_ids::AUTOMATION_SAVE);
    page.settle(&inbox);
    assert_eq!(page.saved_automations().len(), 1);
}

#[test]
fn a_new_automation_belongs_to_the_project_where_it_was_begun() {
    let mut page = Page::open_automations();
    page.click(target_ids::AUTOMATIONS_NEW);
    page.type_into(target_ids::AUTOMATION_COST_LIMIT, "2");
    page.desk.send(AutomationMsg::HideEditor);
    let here = page.project.as_str().to_owned();
    let other = page.other_project();
    let draft = page.desk.store().project_page().automations().draft();
    page.desk.send(ProjectPageMsg::Open(other.clone()));
    page.desk.send(AutomationMsg::OpenNew);
    assert_eq!(draft.project_id().get_untracked(), other);
    assert_eq!(draft.cost_limit().get_untracked(), "");
    page.desk.send(AutomationMsg::HideEditor);
    page.desk.send(ProjectPageMsg::Open(here.clone()));
    page.desk.send(AutomationMsg::OpenNew);
    assert_eq!(draft.project_id().get_untracked(), here);
    assert_eq!(draft.cost_limit().get_untracked(), "2");
}

#[test]
fn a_run_ends_with_its_deleted_automation() {
    let mut page = Page::open_automations();
    let steps = crate::store::new_step(StepKind::Wait, &[], false);
    let saved = page.automation("巡检", |input| input.steps = steps.into_iter().collect());
    page.select_automation(&saved);
    page.click(target_ids::AUTOMATION_RUN_NOW);
    let store = page.desk.store();
    assert_eq!(untrack(|| active_runs(store)).len(), 1);
    let toast = page.toast();
    page.desk.send(AutomationMsg::Delete(saved.id.clone()));
    let message = store.shell().confirm_message().get_untracked();
    assert!(message.contains("终止"), "{message}");
    page.desk.send(ShellMsg::ConfirmPendingAction);
    page.handle_program_messages();
    assert!(page.saved_automations().is_empty());
    assert!(untrack(|| active_runs(store)).is_empty());
    // The thread that ran it finds nothing any more.
    page.desk.send(AutomationMsg::RunFinished {
        id: saved.id,
        name: saved.name,
        result: Ok(None),
    });
    assert_eq!(page.toast(), toast);
}

#[test]
fn an_automation_moved_during_a_run_goes_on_in_its_new_project() {
    let mut page = Page::open_automations();
    let other = page.other_project();
    let here = page.project.as_str().to_owned();
    let wait = crate::store::new_step(StepKind::Wait, &[], false).unwrap();
    let agent = crate::store::new_step(StepKind::Agent, std::slice::from_ref(&wait), false);
    let mut agent = agent.unwrap();
    if let WorkflowAction::Agent(step) = &mut agent.action {
        step.prompt = "检查依赖".into();
    }
    let step = agent.id.clone();
    let saved = page.automation("巡检", |input| {
        input.project_id = Some(here.clone());
        input.steps = vec![wait, agent];
    });
    page.select_automation(&saved);
    page.click(target_ids::AUTOMATION_RUN_NOW);
    page.desk.send(AutomationMsg::Edit(saved.id.clone()));
    page.handle_program_messages();
    page.choose(target_ids::AUTOMATION_PROJECT, &other);
    page.click(target_ids::AUTOMATION_SAVE);

    let store = page.desk.store();
    let finish = |page: &mut Page, project: &str| {
        page.desk.send(ProjectPageMsg::Open(project.to_owned()));
        page.show_tab(ProjectPageView::Automations);
        let run = untrack(|| active_runs(store)).remove(0);
        page.desk
            .send(AutomationMsg::ShowRun(run.id.as_str().into()));
        page.handle_program_messages();
        page.click(target_ids::RUN_SKIP);
        page.click(&target_ids::run_conversation_target_id(
            run.id.as_str(),
            &step,
        ));
        assert_eq!(store.shell().active_project_id().get_untracked(), project);
        page.show();
    };
    finish(&mut page, &here);
    page.desk.send(AutomationMsg::Run(saved.id));
    page.handle_program_messages();
    finish(&mut page, &other);
}

#[test]
fn runs_the_user_closed_stay_closed_when_another_begins() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    let completed = ProductWorkflowRunStatus::Completed;
    let run = |id: &str| run_of(&saved, id, completed, Some("conversation"));
    page.show_runs(vec![run("run-1")]);
    page.select_automation(&saved);
    let is_open =
        |page: &Page, id: &str| page.is_shown(&target_ids::run_conversation_target_id(id, "agent"));
    assert!(is_open(&page, "run-1"));
    page.click(&target_ids::automation_run_target_id("run-1"));
    page.show_runs(vec![run("run-2"), run("run-1")]);
    assert!(!is_open(&page, "run-1"));
    assert!(!is_open(&page, "run-2"));
    page.click(&target_ids::automation_run_target_id("run-2"));
    assert!(is_open(&page, "run-2"));
}

#[test]
fn a_late_list_does_not_bring_back_a_deleted_conversation() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    let conversation = page.conversation("巡检");
    let store = page.desk.store();
    let rows = store.shell().conversations();
    let row = rows.get_untracked();
    let row = row.into_iter().find(|row| row.id == conversation).unwrap();
    page.with_harness(|harness| {
        let id = ConversationId::new(&conversation).unwrap();
        harness.delete_conversation(&id).unwrap();
    });
    rows.update(|rows| rows.retain(|row| row.id != conversation));
    page.desk
        .send(AutomationMsg::Loaded(Some(AutomationsLoaded {
            automations: vec![saved],
            conversations: vec![row],
            ..AutomationsLoaded::default()
        })));
    assert!(
        rows.get_untracked()
            .iter()
            .all(|row| row.id != conversation)
    );
}

#[test]
fn an_interval_of_an_older_version_is_raised_to_a_minute() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |input| input.interval_secs = 20);
    page.desk.send(AutomationMsg::Edit(saved.id));
    page.handle_program_messages();
    page.type_into(target_ids::AUTOMATION_NAME, "每分钟巡检");
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = &page.saved_automations()[0];
    assert_eq!(saved.name, "每分钟巡检");
    assert_eq!(saved.interval_secs, 60);
}

#[test]
fn escape_closes_an_open_list_before_the_editor() {
    let mut page = Page::open_automations();
    page.fill_editor("巡检");
    let automations = page.desk.store().project_page().automations();
    let is_open = |page: &Page, target: &str| {
        let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let context = page.desk.document.context();
        let menu = session
            .targets
            .mounted_node_id(context.world(), target)
            .unwrap();
        let menu = Entity::<nana_ui::runtime::ActionMenu>::from_stable_id(menu);
        context.read(menu, |menu| menu.popover.open).unwrap()
    };
    page.click(target_ids::AUTOMATION_RHYTHM);
    assert!(is_open(&page, target_ids::AUTOMATION_RHYTHM));
    page.route("Escape", false);
    assert!(automations.editor_open().get_untracked());
    assert!(!is_open(&page, target_ids::AUTOMATION_RHYTHM));
    page.click(target_ids::AUTOMATION_PROJECT);
    // A press with the pointer focuses the field as well.
    let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
    let document = session.document;
    let context = page.desk.document.context_mut();
    let field = session
        .targets
        .mounted_node_id(context.world(), target_ids::AUTOMATION_PROJECT)
        .unwrap();
    context.focus_node(document, field).unwrap();
    assert!(
        page.desk
            .document
            .context()
            .read(
                Entity::<nana_ui::runtime::Select>::from_stable_id(field),
                |select| select.menu.opened,
            )
            .unwrap()
    );
    page.route("Escape", false);
    assert!(automations.editor_open().get_untracked());
    page.route("Escape", false);
    assert!(!automations.editor_open().get_untracked());
}

#[test]
fn a_run_with_more_to_do_is_ended_after_a_question() {
    let mut page = Page::open_first(&answers(Vec::new()));
    let task = page.flow();
    page.click(target_ids::AUTOMATION_STOP);
    assert!(page.asks());
    let waiting = ProductWorkflowRunStatus::Waiting;
    assert_eq!(page.shown_run().status, waiting);
    page.desk.send(ShellMsg::ConfirmPendingAction);
    page.handle_program_messages();
    let cancelled = ProductWorkflowRunStatus::Cancelled;
    assert_eq!(page.shown_run().status, cancelled);
    // Only now the task can be done by the workflow again.
    page.show_tab(ProjectPageView::Tasks);
    page.select(&task);
    page.start(target_ids::TASK_START_FLOW);
    assert_eq!(page.shown_run().status, waiting);
}

#[test]
fn a_limit_of_a_run_is_changed_from_its_menu() {
    let mut page = Page::open_first(&answers(Vec::new()));
    page.flow();
    page.click(target_ids::RUN_MENU);
    page.click(target_ids::RUN_CHANGE_LIMIT);
    page.type_into(target_ids::RUN_LIMIT, "很多");
    page.desk.try_click(target_ids::RUN_SAVE_LIMIT);
    page.handle_program_messages();
    assert_eq!(page.shown_run().cost_limit_cents, Some(1_000));
    page.type_into(target_ids::RUN_LIMIT, "12.5");
    page.click(target_ids::RUN_SAVE_LIMIT);
    let run = page.shown_run();
    assert_eq!(run.cost_limit_cents, Some(1_250));
    assert_eq!(run.status, ProductWorkflowRunStatus::Waiting);
    assert!(!page.is_shown(target_ids::RUN_LIMIT));
}

#[test]
fn a_run_of_one_step_at_its_limit_goes_on_or_ends_from_its_automation() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    let at_limit = |id: &str| {
        let waiting = ProductWorkflowRunStatus::Waiting;
        let mut run = run_of(&saved, id, waiting, Some("conversation"));
        run.cost_limit_cents = Some(200);
        run.actions = vec![RunAction::Retry, RunAction::End];
        let attempt = run.steps[0].attempt.as_mut().unwrap();
        attempt.waits_for = Some(StepWait::CostLimit);
        run
    };
    page.show_runs(vec![at_limit("run-1")]);
    page.select_automation(&saved);
    page.click(target_ids::RUN_RAISE_LIMIT);
    page.type_into(target_ids::RUN_LIMIT, "5");
    assert!(page.is_shown(target_ids::RUN_SAVE_LIMIT));
    page.click(target_ids::RUN_CANCEL_LIMIT);
    assert!(page.is_shown(target_ids::AUTOMATION_STOP));
}

#[test]
fn an_automation_with_lost_settings_says_why_it_is_off_until_it_is_saved_again() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |input| input.enabled = true);
    page.with_harness(|harness| {
        let id = lilia_contracts::WorkflowId::new(&saved.id).unwrap();
        harness
            .product_store()
            .transact(|tx| {
                let stored = tx.workflow(id.as_str())?.unwrap();
                let mut broken = stored.clone();
                broken.definition_ref = Some("{\"interval_secs\":\"often\"}".into());
                tx.update_workflow(&stored, broken)
            })
            .unwrap();
        let (tell, heard) = std::sync::mpsc::channel();
        let report = move |ended: Result<Option<_>, lilia_harness::HarnessError>| {
            let _ = tell.send(ended.map(|run| run.is_some()));
        };
        harness.turn_executor().start_due_automations(report);
        while heard.recv().is_ok() {}
    });
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    let store = page.desk.store();
    let spec = untrack(|| find_automation(store, &saved.id)).unwrap();
    assert!(!spec.enabled);
    let run = untrack(|| crate::store::last_run(store, &saved.id)).unwrap();
    let (step, attempt) = crate::store::current_step(&run).unwrap();
    let said = crate::store::attempt_text(RunState::Failed, attempt);
    assert_eq!(said, attempt.error);
    assert!(step.attempt.is_some() && !said.unwrap().is_empty());

    page.desk.send(AutomationMsg::Edit(saved.id.clone()));
    page.handle_program_messages();
    let draft = store.project_page().automations().draft();
    assert!(draft.get_untracked().refusal().is_some());
    page.type_into(target_ids::AUTOMATION_PROMPT, "检查依赖");
    page.click(target_ids::AUTOMATION_SAVE);
    page.desk.send(AutomationMsg::SetEnabled {
        id: saved.id.clone(),
        enabled: true,
    });
    page.handle_program_messages();
    assert!(page.saved_automations()[0].enabled);
}

#[test]
fn a_role_gets_an_agent_that_later_runs_use() {
    let mut page = Page::open();
    page.with_harness(|harness| {
        let mode = lilia_harness::LiliaMode::Standard;
        let profile = lilia_harness::LiliaProfileSpec::default_for_mode(mode);
        harness
            .save_custom_profile("careful-review", &profile)
            .unwrap();
    });
    let store = page.desk.store();
    page.desk.app.sync_custom_profiles(store);
    let task = page.add("旧调用方改用新入口", |_| {});
    page.select(&task);
    page.click(&target_ids::task_role_target_id("review"));
    page.click(&target_ids::task_role_choice_target_id("review", 1));
    let agents = |page: &Page| {
        page.with_harness(|harness| harness.turn_executor().task_agents(&task.id).unwrap())
    };
    let review = ProductRole::Review;
    assert_eq!(agents(&page)[&review].0, "careful-review");
    page.click(&target_ids::task_role_target_id("review"));
    page.click(&target_ids::task_role_choice_target_id("review", 0));
    assert!(agents(&page).is_empty());
}

#[test]
fn steps_are_put_together_in_the_editor() {
    let mut page = Page::open_automations();
    page.fill_editor("整理失败的测试");
    let add = |page: &mut Page, kind: StepKind| {
        page.click(target_ids::AUTOMATION_ADD_STEP);
        page.click(&target_ids::automation_new_step_target_id(&format!(
            "{kind:?}"
        )));
    };
    add(&mut page, StepKind::Condition);
    add(&mut page, StepKind::Agent);
    // It does not say yet what to do.
    page.desk.try_click(target_ids::AUTOMATION_SAVE);
    page.handle_program_messages();
    assert!(page.saved_automations().is_empty());
    page.type_into(target_ids::AUTOMATION_PROMPT, "修复失败的测试");
    page.pick(target_ids::AUTOMATION_PERMISSION, "自动编辑");
    add(&mut page, StepKind::Confirm);
    page.type_into(target_ids::AUTOMATION_QUESTION, "要不要修复？");
    let draft = page.desk.store().project_page().automations().draft();
    let confirm = draft.open_step().get_untracked();
    page.click(&target_ids::automation_step_menu_target_id(&confirm));
    page.click(&target_ids::automation_step_action_target_id(
        &confirm, "up",
    ));
    // What it was to go back to is behind it now.
    page.pick(target_ids::AUTOMATION_SEND_BACK_TO, "第 1 步");
    page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::TaskDone.label());
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = page.saved_automations().remove(0);
    assert_eq!(saved.on_event, Some(TaskEvent::Done));
    let kinds: Vec<_> = saved.steps.iter().map(crate::store::step_kind).collect();
    assert_eq!(
        kinds,
        [
            StepKind::Agent,
            StepKind::Condition,
            StepKind::Confirm,
            StepKind::Agent
        ]
    );
    let WorkflowAction::Condition(condition) = &saved.steps[1].action else {
        panic!("not a condition");
    };
    assert_eq!(condition.then, ConditionOutcome::End);
    assert_eq!(
        condition.when,
        StepCondition::Result {
            step: saved.steps[0].id.clone(),
            problems: false
        }
    );
    assert_eq!(
        agent_of(&saved.steps[3]).permission_mode.as_deref(),
        Some(LiliaPermissionMode::AutoEdit.as_str())
    );
}

#[test]
fn a_step_is_tried_again_as_often_and_as_late_as_the_user_chose() {
    let mut page = Page::open_automations();
    page.fill_editor("巡检");
    assert_eq!(
        page.name(target_ids::AUTOMATION_RETRIES),
        "失败后：不自动重试"
    );
    assert!(!page.is_shown(target_ids::AUTOMATION_RETRY_AFTER));
    page.pick(target_ids::AUTOMATION_RETRIES, "自动重试 2 次");
    page.pick(target_ids::AUTOMATION_RETRY_AFTER, "间隔 10 分钟");
    // The time stays when only the number changes.
    page.pick(target_ids::AUTOMATION_RETRIES, "自动重试 3 次");
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = page.saved_automations().remove(0);
    let retry = StepRetry {
        times: 3,
        after_secs: 600,
    };
    assert_eq!(agent_of(&saved.steps[0]).retry, Some(retry));

    page.edit(&saved);
    page.pick(target_ids::AUTOMATION_RETRIES, "不自动重试");
    assert!(!page.is_shown(target_ids::AUTOMATION_RETRY_AFTER));
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = page.saved_automations().remove(0);
    let steps = crate::store::automation_steps(&saved);
    assert_eq!(agent_of(&steps[0]).retry, None);
}

/// An automation whose first step is tried again twice by itself, 5 minutes after each failure.
fn retried(input: &mut SaveAutomationInput) {
    let step = |id: &str, prompt: &str| {
        let mode = Some(LiliaPermissionMode::Ask);
        crate::store::agent_step(id.into(), prompt.into(), mode)
    };
    let mut first = step("find", "运行全部测试，找出失败的原因");
    if let WorkflowAction::Agent(agent) = &mut first.action {
        agent.retry = Some(StepRetry {
            times: 2,
            after_secs: 300,
        });
    }
    input.steps = vec![first, step("fix", "修复失败的测试")];
}

/// Answers once `is_down` says that the model is back.
fn unreliable(is_down: &Arc<AtomicBool>) -> Arc<ScriptedAdapter> {
    let is_down = Arc::clone(is_down);
    ScriptedAdapter::with_script(move |_| match is_down.load(Ordering::SeqCst) {
        true => Err(ProtocolError {
            code: "agent.adapter.timeout".into(),
            class: ProtocolErrorClass::RateLimited,
            message: "timed out - retry in 100ms".into(),
            retry_after_ms: Some(1),
        }),
        false => text("看过了"),
    })
}

/// Runs an automation whose model does not answer until its first step waits to be tried again.
fn waiting_for_a_retry(page: &mut Page) -> RunView {
    let project = page.project.as_str().to_owned();
    let saved = page.automation("每天整理失败的测试", |input| {
        input.project_id = Some(project);
        retried(input);
    });
    page.desk.send(AutomationMsg::Run(saved.id.clone()));
    page.handle_program_messages();
    let store = page.desk.store();
    assert!(store.shell().toast_message().get_untracked().is_empty());
    let run = untrack(|| crate::store::last_run(store, &saved.id)).unwrap();
    let id = run.id.as_str().to_owned();
    page.desk.send(AutomationMsg::ShowRun(id));
    page.handle_program_messages();
    let run = page.shown_run();
    let state = untrack(|| run_state(store, &run));
    assert_eq!(state, RunState::Retries, "{run:?}");
    run
}

#[test]
fn a_run_that_waits_to_try_again_goes_on_when_the_user_wants_it() {
    let is_down = Arc::new(AtomicBool::new(true));
    let mut page = Page::open_first(&unreliable(&is_down));
    page.show_tab(ProjectPageView::Automations);
    waiting_for_a_retry(&mut page);
    assert!(!page.is_shown(target_ids::RUN_SKIP));

    is_down.store(false, Ordering::SeqCst);
    page.click(target_ids::RUN_RETRY);
    let run = page.shown_run();
    assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
    assert_eq!(run.steps[0].attempt.clone().unwrap().number, 2);
}

#[test]
fn a_run_that_waits_to_try_again_can_be_left_as_it_failed() {
    let is_down = Arc::new(AtomicBool::new(true));
    let mut page = Page::open_first(&unreliable(&is_down));
    page.show_tab(ProjectPageView::Automations);
    waiting_for_a_retry(&mut page);

    page.click(target_ids::RUN_STOP_RETRYING);
    let run = page.shown_run();
    assert_eq!(run.status, ProductWorkflowRunStatus::Failed);
    assert_eq!(run.steps[0].attempt.clone().unwrap().number, 1);
    assert!(!page.is_shown(target_ids::RUN_STOP_RETRYING));
    assert!(page.is_shown(target_ids::RUN_RETRY));
    assert!(page.is_shown(target_ids::RUN_SKIP));
}

/// Set `LILIA_AUTOMATION_SNAPSHOT_DIR` to keep the images.
#[test]
fn trying_a_step_again_fits_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let is_down = Arc::new(AtomicBool::new(true));
    let mut page = Page::open_first(&unreliable(&is_down));
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    page.show_tab(ProjectPageView::Automations);
    let run = waiting_for_a_retry(&mut page);
    let automation = page.saved_automations().remove(0);
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        for (width, height) in [(1280, 800), (560, 800)] {
            page.set_theme(theme);
            page.desk.viewport = Size::new(width, height);
            let mut shot = |page: &mut Page, step: &str| {
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_AUTOMATION_SNAPSHOT_DIR",
                    &format!("retry-{step}-{width}-{name}"),
                );
            };
            page.desk
                .send(AutomationMsg::ShowRun(run.id.as_str().to_owned()));
            shot(&mut page, "run");
            page.edit(&automation);
            let draft = page.desk.store().project_page().automations().draft();
            draft.open_step().set("find".into());
            shot(&mut page, "edit");
            page.desk.send(AutomationMsg::CancelEditor);
        }
    }
}

#[test]
fn an_edit_keeps_what_the_editor_does_not_show() {
    let mut page = Page::open_automations();
    let retry = StepRetry {
        times: 2,
        after_secs: 45,
    };
    let saved = page.automation("巡检", |input| {
        input.skip_missed = true;
        input.once_at_ms = Some(1_990_000_000_000 / 60_000 * 60_000);
        input.steps = vec![WorkflowStep {
            id: "look".into(),
            name: "检查".into(),
            action: WorkflowAction::Agent(lilia_contracts::AgentStep {
                prompt: "检查依赖".into(),
                permission_mode: Some(LiliaPermissionMode::ReadOnly.as_str().into()),
                retry: Some(retry),
                ..Default::default()
            }),
        }];
    });
    page.desk.send(AutomationMsg::Edit(saved.id.clone()));
    page.handle_program_messages();
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    page.click(target_ids::AUTOMATION_SAVE);
    let changed = page.saved_automations().remove(0);
    assert_eq!(changed.name, "每日巡检");
    assert_eq!(changed.steps, saved.steps);
    assert_eq!(changed.once_at_ms, saved.once_at_ms);
    assert!(changed.skip_missed);
}

#[test]
fn escape_closes_the_editor_and_keeps_what_was_written() {
    let mut page = Page::open_automations();
    page.fill_editor("巡检");
    let store = page.desk.store();
    let modal = crate::store::active_modal_untracked(store);
    assert_eq!(modal, Some(crate::store::ModalSurface::AutomationEditor));
    page.route("Escape", false);
    let automations = store.project_page().automations();
    assert!(!automations.editor_open().get_untracked());
    page.click(target_ids::AUTOMATIONS_NEW);
    let name = automations.draft().name().get_untracked();
    assert_eq!(name, "巡检");
}

#[test]
fn a_run_waits_for_the_user_until_they_answered_in_its_conversation() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    let conversation = page.conversation("巡检");
    let waiting = ProductWorkflowRunStatus::Waiting;
    let mut run = run_of(&saved, "run-1", waiting, Some(&conversation));
    run.steps[0].attempt.as_mut().unwrap().waits_for = Some(StepWait::Answer);
    let store = page.desk.store();
    let state = || untrack(|| run_state(store, &run));
    assert_eq!(state(), RunState::NeedsYou);
    store.shell().conversations().update(|rows| {
        let row = rows.iter_mut().find(|row| row.id == conversation);
        row.unwrap().run_state = ConversationRunState::Running;
    });
    assert_eq!(state(), RunState::Running);
}

#[test]
fn an_unsaved_edit_stays_while_another_automation_runs() {
    let mut page = Page::open_automations();
    let one = page.automation("巡检", |_| {});
    let two = page.automation("另一个", |_| {});
    page.select_automation(&one);
    page.click(target_ids::AUTOMATION_MENU);
    page.click(target_ids::AUTOMATION_EDIT);
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    page.route("Escape", false);
    page.select_automation(&two);
    page.click(target_ids::AUTOMATION_RUN_NOW);
    page.edit(&one);
    let draft = page.desk.store().project_page().automations().draft();
    assert_eq!(draft.name().get_untracked(), "每日巡检");
}

#[test]
fn an_older_automation_leaves_its_conversation_only_for_what_does_not_fit_there() {
    let mut page = Page::open_automations();
    let conversation = page.conversation("巡检");
    let saved = page.automation("巡检", |input| {
        input.on_event = Some(TaskEvent::Done);
        input.conversation_id = Some(conversation.clone());
    });
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    assert!(!page.is_shown(target_ids::AUTOMATION_NEW_CONVERSATION));
    page.click(target_ids::AUTOMATION_SAVE);
    let renamed = page.saved_automations().remove(0);
    assert_eq!(renamed.conversation_id, Some(conversation));
    // Nobody chose a permission, so none is chosen by saving.
    assert_eq!(renamed.permission_mode, None);

    page.edit(&saved);
    page.pick(target_ids::AUTOMATION_ROLE, ProductRole::Review.label());
    assert!(page.is_shown(target_ids::AUTOMATION_NEW_CONVERSATION));
    page.click(target_ids::AUTOMATION_SAVE);
    let reviews = page.saved_automations().remove(0);
    assert_eq!(agent_of(&reviews.steps[0]).role, Some(ProductRole::Review));
    assert_eq!(agent_of(&reviews.steps[0]).prompt, saved.prompt);
    assert_eq!(reviews.conversation_id, None);
}

#[test]
fn a_step_is_given_an_agent_by_its_display_name() {
    let mut page = Page::open_automations();
    page.save_agent("reviewer", Some("代码审查"));
    page.save_agent("second", Some("代码审查"));
    page.fill_editor("巡检");
    assert!(!page.is_shown(target_ids::AUTOMATION_ROLE));
    page.pick(target_ids::AUTOMATION_AGENT, "代码审查（second）");
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = page.saved_automations().remove(0);
    assert_eq!(agent_of(&saved.steps[0]).agent.as_deref(), Some("second"));

    page.edit(&saved);
    page.pick(target_ids::AUTOMATION_AGENT, "默认代理");
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = page.saved_automations().remove(0);
    let agents = saved.steps.iter().map(|step| &agent_of(step).agent);
    assert!(agents.flatten().next().is_none());
}

#[test]
fn a_step_without_a_permission_shows_the_lower_one_of_its_agent() {
    use LiliaPermissionMode::{Bypass, ReadOnly};
    let mut page = Page::open_automations();
    page.with_harness(|harness| {
        let mode = lilia_harness::LiliaMode::Standard;
        let mut profile = lilia_harness::LiliaProfileSpec::default_for_mode(mode);
        for (name, own) in [("careful", ReadOnly), ("free", Bypass)] {
            profile.default_permission_mode = Some(own);
            harness.save_custom_profile(name, &profile).unwrap();
        }
    });
    let store = page.desk.store();
    page.desk.app.sync_custom_profiles(store);
    let mut shown = |agent: Option<&str>, mode: Option<LiliaPermissionMode>| {
        let mut step = crate::store::agent_step("look".into(), "看看".into(), mode);
        if let WorkflowAction::Agent(chosen) = &mut step.action {
            chosen.agent = agent.map(str::to_owned);
        }
        let saved = page.automation("巡检", |input| input.steps = vec![step]);
        untrack(|| automation_permission(store, &saved)).unwrap()
    };
    let default = shown(None, None);
    assert_eq!(shown(Some("free"), None), default);
    let careful = shown(Some("careful"), None);
    assert_ne!(careful, default);
    assert!(careful.contains(permission_label(ReadOnly)), "{careful}");
    assert_eq!(
        shown(Some("careful"), Some(Bypass)),
        permission_label(Bypass)
    );
}

#[test]
fn a_choice_that_the_trigger_does_not_allow_is_shown_and_not_saved() {
    let mut page = Page::open_automations();
    page.save_agent("reviewer", None);
    page.fill_editor("巡检");
    let note = target_ids::AUTOMATION_AGENT_NOTE;
    page.pick(target_ids::AUTOMATION_AGENT, "reviewer");
    assert!(!page.is_shown(note));
    page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::TaskDone.label());
    assert!(page.is_shown(note) && !page.is_shown(target_ids::AUTOMATION_AGENT));
    // The choice is there again with the trigger.
    page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::Daily.label());
    assert!(!page.is_shown(note));
    let draft = page.desk.store().project_page().automations().draft();
    let chosen = draft.steps().get_untracked();
    assert_eq!(agent_of(&chosen[0]).agent.as_deref(), Some("reviewer"));

    page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::TaskDone.label());
    page.pick(target_ids::AUTOMATION_ROLE, ProductRole::Review.label());
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = page.saved_automations().remove(0);
    let step = agent_of(&saved.steps[0]).clone();
    assert_eq!((step.role, step.agent), (Some(ProductRole::Review), None));

    page.edit(&saved);
    page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::Daily.label());
    assert!(page.is_shown(note));
    page.click(target_ids::AUTOMATION_SAVE);
    let saved = page.saved_automations().remove(0);
    let roles = saved.steps.iter().map(|step| agent_of(step).role);
    assert!(roles.flatten().next().is_none());
}

#[test]
fn an_agent_that_is_gone_is_shown_where_it_was_chosen() {
    let mut page = Page::open_automations();
    page.save_agent("reviewer", None);
    let chosen = |prompt: &str| {
        let mut step = crate::store::agent_step(prompt.into(), prompt.into(), None);
        if let WorkflowAction::Agent(agent) = &mut step.action {
            agent.agent = Some("reviewer".into());
        }
        step
    };
    let saved = page.automation("巡检", |input| {
        input.steps = vec![
            crate::store::agent_step("look".into(), "看看".into(), None),
            chosen("write"),
        ];
    });
    let store = page.desk.store();
    let problems = || untrack(|| automation_agent_problems(store, &saved));
    assert!(problems().is_empty());
    page.with_harness(|harness| {
        lilia_harness::delete_custom_profile(harness.paths(), "reviewer").unwrap()
    });
    page.desk.app.sync_custom_profiles(store);
    assert_eq!(problems(), ["第 2 步：这个代理已被删除，请重新选择。"]);
    page.edit(&saved);
    assert!(page.is_shown(target_ids::AUTOMATION_AGENT_NOTE));
}

#[test]
fn saving_shows_first_that_a_change_elsewhere_leaves_no_place_for_the_agent() {
    let mut page = Page::open_automations();
    page.save_agent("reviewer", None);
    let saved = page.automation("巡检", |input| {
        input.steps = vec![crate::store::agent_step("look".into(), "看看".into(), None)];
    });
    page.edit(&saved);
    page.pick(target_ids::AUTOMATION_AGENT, "reviewer");
    page.automation("巡检", |input| {
        input.id = Some(saved.id.clone());
        input.on_event = Some(TaskEvent::Done);
        input.steps = saved.steps.clone();
    });
    page.click(target_ids::AUTOMATION_SAVE);
    assert!(page.is_editing() && page.is_shown(target_ids::AUTOMATION_AGENT_NOTE));
    page.look();
    page.click(target_ids::AUTOMATION_SAVE);
    let merged = page.saved_automations().remove(0);
    assert_eq!(merged.on_event, Some(TaskEvent::Done));
    assert_eq!(agent_of(&merged.steps[0]).agent, None);
}

#[test]
fn a_change_elsewhere_does_not_take_the_chosen_agent_away() {
    let mut page = Page::open_automations();
    page.save_agent("reviewer", None);
    let saved = page.automation("巡检", |input| {
        input.steps = vec![crate::store::agent_step("look".into(), "看看".into(), None)];
    });
    page.edit(&saved);
    page.pick(target_ids::AUTOMATION_AGENT, "reviewer");
    page.automation("在别处改名", |input| {
        input.id = Some(saved.id.clone());
        input.steps = saved.steps.clone();
    });
    page.save_merged();
    let merged = page.saved_automations().remove(0);
    assert_eq!(merged.name, "在别处改名");
    let agent = &agent_of(&merged.steps[0]).agent;
    assert_eq!(agent.as_deref(), Some("reviewer"));
}

#[test]
fn an_agent_chosen_elsewhere_is_shown_before_it_is_saved() {
    let mut page = Page::open_automations();
    page.save_agent("reviewer", None);
    let step = crate::store::agent_step("look".into(), "看看".into(), None);
    let saved = page.automation("巡检", |input| input.steps = vec![step.clone()]);
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    page.automation("巡检", |input| {
        input.id = Some(saved.id.clone());
        input.steps = vec![step];
        if let WorkflowAction::Agent(agent) = &mut input.steps[0].action {
            agent.agent = Some("reviewer".into());
        }
    });
    page.click(target_ids::AUTOMATION_SAVE);
    assert!(page.is_editing());
    assert!(page.name(target_ids::AUTOMATION_AGENT).contains("reviewer"));
    page.look();
    page.click(target_ids::AUTOMATION_SAVE);
    let merged = page.saved_automations().remove(0);
    assert_eq!(merged.name, "每日巡检");
    let agent = &agent_of(&merged.steps[0]).agent;
    assert_eq!(agent.as_deref(), Some("reviewer"));
}

#[test]
fn the_user_hears_that_a_run_starts_later() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    let mut run = page.with_harness(|harness| harness.run_automation_now(&saved.id).unwrap());
    run.status = ProductWorkflowRunStatus::Running;
    run.run_status = AutomationRunStatus::Queued;
    page.desk.send(AutomationMsg::RunFinished {
        id: saved.id,
        name: saved.name,
        result: Ok(Some(Box::new(run))),
    });
    assert_eq!(page.toast(), "“巡检”会在它所用的会话空闲后开始");
}

#[test]
fn a_started_flow_keeps_the_limit_that_was_set_then() {
    let mut page = Page::open();
    page.flow();
    assert_eq!(page.shown_run().cost_limit_cents, Some(1_000));
    let store = page.desk.store();
    let limit = store.settings().draft_flow_cost_limit();
    let save = |page: &mut Page, typed: &str| {
        limit.set(typed.into());
        page.desk.send(SettingsMsg::SaveFlowCostLimit);
        page.with_harness(|harness| harness.flow_cost_limit_cents())
    };
    assert_eq!(save(&mut page, "2.50"), Some(250));
    assert_eq!(save(&mut page, "abc"), Some(250));
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    assert_eq!(page.shown_run().cost_limit_cents, Some(1_000));
    assert_eq!(save(&mut page, ""), None);
    page.flow();
    assert_eq!(page.shown_run().cost_limit_cents, None);
}

#[test]
fn an_edit_does_not_change_what_the_steps_may_do() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |input| {
        input.permission_mode = Some(LiliaPermissionMode::AutoEdit);
        input.steps = vec![crate::store::agent_step("look".into(), "看看".into(), None)];
    });
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    page.click(target_ids::AUTOMATION_SAVE);
    let changed = page.saved_automations().remove(0);
    assert_eq!(changed.name, "每日巡检");
    assert_eq!(
        step_permission(agent_of(&changed.steps[0])),
        Some(LiliaPermissionMode::AutoEdit)
    );
}

#[test]
fn a_step_may_do_what_the_user_chose_beside_one_without_a_choice() {
    let writes = |file: &'static str, prompt: &'static str| {
        move |request: &ModelGenerateRequest| {
            let last = request.request.messages.last().unwrap();
            if last.role == AgentRole::User && last.content.contains(prompt) {
                let input = json!({ "path": file, "content": "x" });
                return tool_call("call", "workspace.write_file", input);
            }
            text("看过了")
        }
    };
    let adapter = ScriptedAdapter::with_script(writes("chosen.txt", "更新依赖"));
    let mut page = Page::open_first(&adapter);
    page.show_tab(ProjectPageView::Automations);
    let conversation = page.conversation("巡检");
    let saved = page.automation("巡检", |input| input.conversation_id = Some(conversation));
    page.edit(&saved);
    page.click(target_ids::AUTOMATION_ADD_STEP);
    page.click(&target_ids::automation_new_step_target_id("Agent"));
    page.type_into(target_ids::AUTOMATION_PROMPT, "更新依赖");
    let bypass = permission_label(LiliaPermissionMode::Bypass);
    page.pick(target_ids::AUTOMATION_PERMISSION, bypass);
    page.click(target_ids::AUTOMATION_SAVE);
    page.select_automation(&saved);
    page.click(target_ids::AUTOMATION_RUN_NOW);
    let runs = page.desk.store().project_page().automations().runs();
    let run = runs.get_untracked().remove(0);
    assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
    assert!(page._workspace.path().join("chosen.txt").exists());

    adapter.set_script(writes("default.txt", "检查依赖"));
    page.select_automation(&saved);
    page.click(target_ids::AUTOMATION_RUN_NOW);
    let run = runs.get_untracked().remove(0);
    let asks = run.steps[0].attempt.as_ref().unwrap();
    assert_eq!(asks.waits_for, Some(StepWait::Answer));
    assert!(!page._workspace.path().join("default.txt").exists());
}

#[test]
fn an_automation_is_not_saved_in_a_project_that_was_deleted_meanwhile() {
    let mut page = Page::open_automations();
    let other = page.other_project();
    page.fill_editor("巡检");
    page.choose(target_ids::AUTOMATION_PROJECT, &other);
    page.with_harness(|harness| {
        let other = ProjectId::new(&other).unwrap();
        harness.delete_project(&other).unwrap();
    });
    page.click(target_ids::AUTOMATION_SAVE);
    assert!(page.saved_automations().is_empty());
    assert!(!page.toast().is_empty());
    let automations = page.desk.store().project_page().automations();
    assert!(automations.editor_open().get_untracked());
    let here = page.project.as_str().to_owned();
    page.choose(target_ids::AUTOMATION_PROJECT, &here);
    page.click(target_ids::AUTOMATION_SAVE);
    assert_eq!(page.saved_automations()[0].project_id, Some(here));
}

#[test]
fn the_user_decides_about_a_draft_of_what_was_changed_elsewhere() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |input| input.cost_limit_cents = Some(100));
    let store_limit = |page: &Page, cents| {
        let mut input = hourly("巡检");
        input.id = Some(saved.id.clone());
        input.cost_limit_cents = Some(cents);
        page.with_harness(|harness| harness.save_automation(input).unwrap());
    };
    let draft = page.desk.store().project_page().automations().draft();
    let reload = |page: &mut Page| {
        page.desk.send(AutomationMsg::Reload);
        page.handle_program_messages();
    };
    // What the user did not touch shows what is saved.
    page.edit(&saved);
    store_limit(&page, 200);
    reload(&mut page);
    assert_eq!(draft.cost_limit().get_untracked(), "2.00");
    assert!(!page.is_shown(target_ids::AUTOMATION_RELOAD));

    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    page.desk.send(AutomationMsg::HideEditor);
    store_limit(&page, 300);
    reload(&mut page);
    page.edit(&saved);
    page.click(target_ids::AUTOMATION_RELOAD);
    assert_eq!(draft.name().get_untracked(), "巡检");
    assert_eq!(draft.cost_limit().get_untracked(), "3.00");
    assert!(!page.is_shown(target_ids::AUTOMATION_RELOAD));

    // Changed while this window does not know of it yet: saving shows it first.
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    store_limit(&page, 400);
    page.click(target_ids::AUTOMATION_SAVE);
    assert_eq!(page.saved_automations()[0].cost_limit_cents, Some(400));
    assert!(page.is_shown(target_ids::AUTOMATION_RELOAD));
    // That was a double click.
    page.click(target_ids::AUTOMATION_SAVE);
    assert_eq!(page.saved_automations()[0].name, "巡检");
    page.look();
    page.save_merged();
    let changed = page.saved_automations().remove(0);
    assert_eq!(
        (changed.name.as_str(), changed.cost_limit_cents),
        ("每日巡检", Some(400))
    );
}

#[test]
fn saving_over_another_change_keeps_what_the_user_did_not_touch() {
    let mut page = Page::open_automations();
    let step =
        |id: &str, prompt: &str, mode| crate::store::agent_step(id.into(), prompt.into(), mode);
    let before = vec![
        step("look", "看看", Some(LiliaPermissionMode::Bypass)),
        step("write", "写下来", None),
    ];
    let saved = page.automation("巡检", |input| input.steps = before.clone());
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_PROMPT, "仔细看看");
    let after = vec![
        step("look", "看看", Some(LiliaPermissionMode::ReadOnly)),
        step("write", "写进文件", None),
    ];
    page.automation("在别处改名", |input| {
        input.id = Some(saved.id.clone());
        input.steps = after;
        input.skip_missed = true;
    });
    assert!(page.is_shown(target_ids::AUTOMATION_RELOAD));
    page.save_merged();
    let merged = page.saved_automations().remove(0);
    assert_eq!(
        (merged.name.as_str(), merged.skip_missed),
        ("在别处改名", true)
    );
    let [look, write] = [0, 1].map(|at| agent_of(&merged.steps[at]).clone());
    assert_eq!(look.prompt, "仔细看看");
    assert_eq!(step_permission(&look), Some(LiliaPermissionMode::ReadOnly));
    assert_eq!(write.prompt, "写进文件");
}

#[test]
fn a_late_answer_to_saving_does_not_close_a_draft_begun_since() {
    let mut page = Page::open_automations();
    page.fill_editor("第一个");
    let (inbox, release) = save_later(&mut page);
    page.click(target_ids::AUTOMATION_CANCEL);
    page.fill_editor("第二个");
    drop(release);
    page.settle(&inbox);
    let automations = page.desk.store().project_page().automations();
    assert!(automations.editor_open().get_untracked());
    page.click(target_ids::AUTOMATION_SAVE);
    page.settle(&inbox);
    let mut names: Vec<_> = page
        .saved_automations()
        .into_iter()
        .map(|one| one.name)
        .collect();
    names.sort();
    assert_eq!(names, ["第一个", "第二个"]);
}

#[test]
fn text_typed_while_saving_stays_and_is_saved_to_the_same_automation() {
    for closes in [false, true] {
        let mut page = Page::open_automations();
        page.fill_editor("巡检");
        let (inbox, release) = save_later(&mut page);
        page.type_into(target_ids::AUTOMATION_PROMPT, "很长的新指令");
        if closes {
            page.desk.send(AutomationMsg::HideEditor);
        }
        drop(release);
        page.settle(&inbox);
        let saved = page.saved_automations().remove(0);
        assert_eq!(agent_of(&saved.steps[0]).prompt, "检查依赖");
        let draft = page.desk.store().project_page().automations().draft();
        if closes {
            page.edit(&saved);
        } else {
            assert!(page.is_focused(target_ids::AUTOMATION_PROMPT));
        }
        assert_eq!(
            agent_of(&draft.steps().get_untracked()[0]).prompt,
            "很长的新指令"
        );
        page.click(target_ids::AUTOMATION_SAVE);
        page.settle(&inbox);
        assert!(!page.is_editing());
        let all = page.saved_automations();
        assert_eq!(all.len(), 1);
        assert_eq!(agent_of(&all[0].steps[0]).prompt, "很长的新指令");
    }
}

#[test]
fn what_was_written_for_a_deleted_automation_becomes_a_new_one() {
    for closes in [false, true] {
        let mut page = Page::open_automations();
        let saved = page.automation("巡检", |input| input.enabled = false);
        page.edit(&saved);
        page.type_into(target_ids::AUTOMATION_PROMPT, "很长的新指令");
        page.with_harness(|harness| harness.delete_automation(&saved.id).unwrap());
        page.desk.send(AutomationMsg::Reload);
        page.handle_program_messages();
        assert!(page.is_shown(target_ids::AUTOMATION_GONE));
        if closes {
            page.desk.send(AutomationMsg::HideEditor);
            page.click(target_ids::AUTOMATIONS_NEW);
            assert!(!page.is_shown(target_ids::AUTOMATION_GONE));
        }
        page.click(target_ids::AUTOMATION_SAVE);
        assert!(!page.is_editing());
        let all = page.saved_automations();
        assert_eq!(all.len(), 1);
        assert_ne!(all[0].id, saved.id);
        assert_eq!(agent_of(&all[0].steps[0]).prompt, "很长的新指令");
        // One that was off does not begin to run by being saved again.
        assert!(!all[0].enabled);
    }
}

#[test]
fn a_closed_draft_of_a_deleted_automation_is_kept_as_a_new_one() {
    for is_saving in [false, true] {
        let mut page = Page::open_automations();
        let saved = page.automation("巡检", |input| input.enabled = false);
        let delete = |page: &Page| {
            page.with_harness(|harness| harness.delete_automation(&saved.id).unwrap());
        };
        page.edit(&saved);
        page.type_into(target_ids::AUTOMATION_PROMPT, "很长的新指令");
        if is_saving {
            delete(&page);
            let (inbox, release) = save_later(&mut page);
            page.desk.send(AutomationMsg::HideEditor);
            drop(release);
            page.settle(&inbox);
        } else {
            page.desk.send(AutomationMsg::HideEditor);
            delete(&page);
            page.desk.send(AutomationMsg::Reload);
            page.handle_program_messages();
        }
        assert!(page.toast().contains("巡检"), "{}", page.toast());
        assert!(page.saved_automations().is_empty());
        let inbox = page.desk.app.run_in_background();
        page.click(target_ids::AUTOMATIONS_NEW);
        page.click(target_ids::AUTOMATION_SAVE);
        page.settle(&inbox);
        let one = page.saved_automations().remove(0);
        assert_eq!(agent_of(&one.steps[0]).prompt, "很长的新指令");
        assert!(!one.enabled);
    }
}

fn confirm_step(id: &str) -> WorkflowStep {
    WorkflowStep {
        id: id.into(),
        name: String::new(),
        action: WorkflowAction::Confirm(ConfirmStep {
            question: "可以吗？".into(),
            send_back_to: None,
        }),
    }
}

fn step_ids(automation: &AutomationSpec) -> Vec<&str> {
    let ids = automation.steps.iter();
    ids.map(|step| step.id.as_str()).collect()
}

fn add_agent(page: &mut Page, prompt: &str, mode: LiliaPermissionMode) {
    page.click(target_ids::AUTOMATION_ADD_STEP);
    page.click(&target_ids::automation_new_step_target_id("Agent"));
    page.type_into(target_ids::AUTOMATION_PROMPT, prompt);
    page.pick(target_ids::AUTOMATION_PERMISSION, permission_label(mode));
}

#[test]
fn steps_changed_on_both_sides_are_brought_together() {
    let [read_only, bypass] = [LiliaPermissionMode::ReadOnly, LiliaPermissionMode::Bypass];
    let step = |id: &str, mode| crate::store::agent_step(id.into(), format!("{id} 的指令"), mode);
    let (a, b) = (step("a", Some(bypass)), step("b", Some(bypass)));
    let lowered = step("a", Some(read_only));
    let cases = [
        (
            vec![lowered.clone(), confirm_step("step-3"), b.clone()],
            vec!["a", "step-3", "b"],
        ),
        // Theirs asks first, and has the name that the user's step would have.
        (
            vec![lowered.clone(), b.clone(), confirm_step("step-3")],
            vec!["a", "b", "step-3"],
        ),
        (vec![b.clone(), lowered.clone()], vec!["b", "a"]),
        (vec![lowered.clone()], vec!["a"]),
    ];
    for (now, ids) in cases {
        for adds in [false, true] {
            let mut page = Page::open_automations();
            let saved = page.automation("巡检", |input| input.steps = vec![a.clone(), b.clone()]);
            page.edit(&saved);
            if adds {
                add_agent(&mut page, "我加的", bypass);
            } else {
                page.type_into(target_ids::AUTOMATION_PROMPT, "我改的");
            }
            page.automation("巡检", |input| {
                input.id = Some(saved.id.clone());
                input.steps = now.clone();
            });
            page.save_merged();
            let merged = page.saved_automations().remove(0);
            let at = ids.iter().position(|id| *id == "a").unwrap();
            let kept = agent_of(&merged.steps[at]);
            assert_eq!(step_permission(kept), Some(read_only));
            let all = step_ids(&merged);
            assert_eq!(all[..ids.len()], ids);
            assert_eq!(all.len() - ids.len(), usize::from(adds));
            let written = if adds {
                agent_of(merged.steps.last().unwrap())
            } else {
                kept
            };
            let expected = if adds { "我加的" } else { "我改的" };
            assert_eq!(written.prompt, expected);
        }
    }
}

#[test]
fn steps_that_do_not_go_together_are_saved_as_a_new_automation() {
    let bypass = Some(LiliaPermissionMode::Bypass);
    let step = |id: &str| crate::store::agent_step(id.into(), format!("{id} 的指令"), bypass);
    // A confirmation was put between the steps the user swaps, or the step was removed that the
    // user writes.
    for (now, swaps, said) in [
        (
            vec![
                step("a"),
                confirm_step("new"),
                step("b"),
                confirm_step("ok"),
            ],
            true,
            "b 的指令",
        ),
        (vec![step("b"), confirm_step("ok")], false, "我写的"),
    ] {
        let mut page = Page::open_automations();
        let saved = page.automation("巡检", |input| {
            input.steps = vec![step("a"), step("b"), confirm_step("ok")];
        });
        page.edit(&saved);
        page.type_into(target_ids::AUTOMATION_PROMPT, "我写的");
        if swaps {
            page.click(&target_ids::automation_step_menu_target_id("a"));
            page.click(&target_ids::automation_step_action_target_id("a", "down"));
        }
        page.automation("巡检", |input| {
            input.id = Some(saved.id.clone());
            input.steps = now.clone();
        });
        page.with_harness(|harness| harness.toggle_automation(&saved.id, false).unwrap());
        page.desk.send(AutomationMsg::Reload);
        page.handle_program_messages();
        page.look();
        let conflict = page.name(target_ids::AUTOMATION_CONFLICT);
        assert!(conflict.contains(said), "{conflict}");
        page.click(target_ids::AUTOMATION_SAVE);
        assert!(!page.is_editing());
        let all = page.saved_automations();
        let (kept, new): (Vec<_>, Vec<_>) = all.into_iter().partition(|one| one.id == saved.id);
        assert_eq!(kept[0].steps, now);
        let ids = if swaps {
            ["b", "a", "ok"]
        } else {
            ["a", "b", "ok"]
        };
        assert_eq!(step_ids(&new[0]), ids);
        assert!(!kept[0].enabled && new[0].enabled);
    }
}

type Change = fn(&mut SaveAutomationInput);

/// What can be changed of an automation of the steps `a`, `wait`, `ok`, `ends` and `b`.
fn changes() -> Vec<(&'static str, Change)> {
    fn agent<'a>(input: &'a mut SaveAutomationInput, id: &str) -> Option<&'a mut AgentStep> {
        let step = input.steps.iter_mut().find(|step| step.id == id)?;
        match &mut step.action {
            WorkflowAction::Agent(agent) => Some(agent),
            _ => None,
        }
    }
    fn without(input: &mut SaveAutomationInput, id: &str) {
        input.steps.retain(|step| step.id != id);
    }
    vec![
        ("nothing", |_| {}),
        ("name", |input| input.name = "别的名字".into()),
        ("limit", |input| input.cost_limit_cents = Some(900)),
        ("trigger", |input| input.on_event = Some(TaskEvent::Ready)),
        ("missed", |input| input.skip_missed = true),
        ("project", |input| input.project_id = None),
        ("off", |input| input.enabled = false),
        ("prompt", |input| {
            agent(input, "b").unwrap().prompt = "别的指令".into();
        }),
        ("permission", |input| {
            let mode = LiliaPermissionMode::Bypass.as_str().to_owned();
            agent(input, "a").unwrap().permission_mode = Some(mode);
        }),
        ("no wait", |input| without(input, "wait")),
        ("no confirmation", |input| without(input, "ok")),
        ("more rounds", |input| {
            for step in &mut input.steps {
                if let WorkflowAction::Condition(condition) = &mut step.action
                    && let ConditionOutcome::GoBack { times, .. } = &mut condition.then
                {
                    *times = 5;
                }
            }
        }),
        ("not the last step", |input| without(input, "b")),
        ("another step", |input| {
            let mode = Some(LiliaPermissionMode::Bypass);
            let step = crate::store::agent_step("c".into(), "发布".into(), mode);
            input.steps.push(step);
        }),
        ("another order", |input| {
            let step = input.steps.pop().unwrap();
            input.steps.insert(1, step);
        }),
    ]
}

#[test]
fn only_what_was_shown_is_saved() {
    let step = |id: &str, action| WorkflowStep {
        id: id.into(),
        name: String::new(),
        action,
    };
    let agent = |id: &str| crate::store::agent_step(id.into(), format!("{id} 的指令"), None);
    let steps = vec![
        agent("a"),
        step(
            "wait",
            WorkflowAction::Wait(WaitStep::Elapsed { minutes: 60 }),
        ),
        confirm_step("ok"),
        step(
            "again",
            WorkflowAction::Condition(ConditionStep {
                when: StepCondition::Result {
                    step: "a".into(),
                    problems: true,
                },
                then: ConditionOutcome::GoBack {
                    step: "a".into(),
                    times: 2,
                },
            }),
        ),
        agent("b"),
    ];
    let mut page = Page::open_automations();
    let project = page.project.as_str().to_owned();
    let mut merged_count = 0;
    for (yours, change) in changes() {
        for (theirs, change_elsewhere) in changes() {
            // The editor cannot switch it off.
            if yours == "off" {
                continue;
            }
            let case = format!("the user: {yours}, elsewhere: {theirs}");
            let mut before = hourly("巡检");
            before.on_event = Some(TaskEvent::Done);
            before.project_id = Some(project.clone());
            before.steps = steps.clone();
            let saved = page.automation("巡检", |input| *input = before.clone());
            page.edit(&saved);
            let automations = page.desk.store().project_page().automations();
            let (mut mine, mut other) = (before.clone(), before);
            change(&mut mine);
            change_elsewhere(&mut other);
            automations.draft().update(|draft| {
                let mut edited = saved.clone();
                edited.name = mine.name;
                edited.cost_limit_cents = mine.cost_limit_cents;
                edited.on_event = mine.on_event;
                edited.skip_missed = mine.skip_missed;
                edited.project_id = mine.project_id;
                edited.steps = mine.steps;
                *draft = AutomationDraft {
                    opened_from: Some(saved.clone()),
                    ..AutomationDraft::of(&edited)
                };
            });
            other.id = Some(saved.id.clone());
            page.with_harness(|harness| harness.save_automation(other.clone()).unwrap());
            page.desk.send(AutomationMsg::Reload);
            page.handle_program_messages();
            page.look();
            let first = automations.draft().get_untracked();
            let mut shown = first.clone();
            let mut presses = 0;
            while page.is_editing() {
                shown = automations.draft().get_untracked();
                let stored = page.saved_automations();
                page.click(target_ids::AUTOMATION_SAVE);
                presses += 1;
                if page.is_editing() {
                    assert!(page.toast().contains("已合并"), "{case}");
                    assert_eq!(page.saved_automations(), stored, "{case}");
                    // The second half of a double click.
                    page.click(target_ids::AUTOMATION_SAVE);
                    assert!(page.is_editing(), "{case}");
                    page.look();
                }
                assert!(presses < 3, "{case}");
            }
            let all = page.saved_automations();
            let is_copy = all.len() > 1;
            let last = all.iter().find(|one| (one.id != saved.id) == is_copy);
            let last = last.unwrap();
            let kept = AutomationDraft::of(last);
            let seen = shown.clone();
            assert_eq!(kept.steps, shown.steps, "{case}");
            assert_eq!(
                (kept.name, kept.cost_limit, kept.schedule, kept.skip_missed),
                (
                    shown.name,
                    shown.cost_limit,
                    shown.schedule,
                    shown.skip_missed
                ),
                "{case}"
            );
            assert_eq!(kept.project_id, shown.project_id, "{case}");
            assert_eq!(last.enabled, theirs != "off", "{case}");
            if !is_copy {
                let is_merged = !first.shows_same(&seen);
                merged_count += usize::from(is_merged);
                assert_eq!(presses, 1 + usize::from(is_merged), "{case}");
            }
            for one in all {
                page.with_harness(|harness| harness.delete_automation(&one.id).unwrap());
            }
            page.desk.send(AutomationMsg::Reload);
            page.handle_program_messages();
        }
    }
    assert!(merged_count > 120, "{merged_count}");
}

#[test]
fn a_change_after_the_merge_is_shown_as_well() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |input| input.cost_limit_cents = Some(100));
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    let draft = page.desk.store().project_page().automations().draft();
    for (cents, shown) in [(200, "2.00"), (300, "3.00")] {
        page.automation("巡检", |input| {
            input.id = Some(saved.id.clone());
            input.cost_limit_cents = Some(cents);
        });
        page.click(target_ids::AUTOMATION_SAVE);
        assert!(page.is_editing());
        assert_eq!(draft.cost_limit().get_untracked(), shown);
    }
    page.look();
    page.click(target_ids::AUTOMATION_SAVE);
    let merged = page.saved_automations().remove(0);
    assert_eq!(
        (merged.name.as_str(), merged.cost_limit_cents),
        ("每日巡检", Some(300))
    );
}

#[test]
fn the_first_step_changed_elsewhere_is_open_and_in_view() {
    let step = |at: usize, mode| {
        let prompt = "检查一件事，写下结果。\n".repeat(6);
        crate::store::agent_step(format!("step-{at}"), prompt, Some(mode))
    };
    let mut steps: Vec<_> = (0..12)
        .map(|at| step(at, LiliaPermissionMode::Ask))
        .collect();
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |input| input.steps = steps.clone());
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    steps[10] = step(10, LiliaPermissionMode::Bypass);
    page.automation("巡检", |input| {
        input.id = Some(saved.id.clone());
        input.steps = steps;
    });
    let card = target_ids::automation_step_target_id("step-10");
    page.click(target_ids::AUTOMATION_SAVE);
    page.desk.layout();
    let shown = page.name(target_ids::AUTOMATION_PERMISSION);
    let bypass = permission_label(LiliaPermissionMode::Bypass);
    assert!(shown.contains(bypass), "{shown}");
    // Both can be clicked without scrolling.
    page.click(target_ids::AUTOMATION_PERMISSION);
    page.click(&target_ids::choice_target_id(
        target_ids::AUTOMATION_PERMISSION,
        0,
    ));
    page.click(&card);
}

#[test]
fn a_new_automation_from_a_refused_merge_is_only_what_was_shown() {
    let step = |id: &str, mode| crate::store::agent_step(id.into(), format!("{id} 的指令"), mode);
    let ask = Some(LiliaPermissionMode::Ask);
    for on in [false, true] {
        let mut page = Page::open_automations();
        let saved = page.automation("巡检", |input| {
            input.enabled = on;
            input.steps = vec![step("a", ask), step("b", ask)];
        });
        page.edit(&saved);
        page.type_into(target_ids::AUTOMATION_PROMPT, "我写的");
        page.automation("在别处改名", |input| {
            input.id = Some(saved.id.clone());
            input.enabled = !on;
            input.steps = vec![step("b", Some(LiliaPermissionMode::Bypass))];
        });
        let draft = page.desk.store().project_page().automations().draft();
        let shown = draft.get_untracked();
        page.click(target_ids::AUTOMATION_SAVE);
        let all = page.saved_automations();
        let copy = all.iter().find(|one| one.id != saved.id).unwrap();
        assert_eq!(copy.enabled, on);
        assert_eq!((&copy.name, &copy.steps), (&shown.name, &shown.steps));
    }
}

#[test]
fn a_new_automation_from_a_refused_merge_has_the_permission_that_was_shown() {
    for types_first in [true, false] {
        let mut page = Page::open_automations();
        let conversation = page.conversation("巡检");
        let id = ConversationId::new(&conversation).unwrap();
        let allow = |page: &mut Page, mode| {
            page.with_harness(|harness| {
                harness
                    .set_conversation_lilia_permission_mode(&id, mode)
                    .unwrap()
            });
        };
        allow(&mut page, LiliaPermissionMode::ReadOnly);
        page.show_tab(ProjectPageView::Automations);
        let saved = page.automation("巡检", |input| {
            input.conversation_id = Some(conversation.clone());
        });
        page.edit(&saved);
        page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
        if types_first {
            page.type_into(target_ids::AUTOMATION_PROMPT, "我写的");
        }
        page.automation("巡检", |input| {
            input.id = Some(saved.id.clone());
            input.steps = vec![crate::store::agent_step("x".into(), "别的".into(), None)];
        });
        if !types_first {
            page.type_into(target_ids::AUTOMATION_PROMPT, "我写的");
        }
        page.handle_program_messages();
        let shown = page.name(target_ids::AUTOMATION_PERMISSION);
        let read_only = permission_label(LiliaPermissionMode::ReadOnly);
        assert!(shown.contains(read_only), "{shown}");
        allow(&mut page, LiliaPermissionMode::Bypass);
        page.click(target_ids::AUTOMATION_SAVE);
        let all = page.saved_automations();
        let copy = all.iter().find(|one| one.id != saved.id).unwrap();
        let mode = step_permission(agent_of(&copy.steps[0]));
        assert_eq!(mode, Some(LiliaPermissionMode::ReadOnly));
    }
}

#[test]
fn the_user_hears_what_was_merged_and_sees_the_first_of_it() {
    type Case = (Change, &'static str, &'static str);
    let cases: [Case; 5] = [
        (
            |input| input.cost_limit_cents = Some(900),
            "费用上限",
            target_ids::AUTOMATION_COST_LIMIT,
        ),
        (
            |input| input.enabled = false,
            "启用状态",
            target_ids::AUTOMATION_RHYTHM,
        ),
        (
            |input| {
                input.cost_limit_cents = Some(900);
                drop(input.steps.remove(6));
            },
            "费用上限、删除了步骤“代理：第 6 件事”",
            target_ids::AUTOMATION_COST_LIMIT,
        ),
        (
            |input| drop(input.steps.pop()),
            "删除了步骤“代理：第 11 件事”",
            "step-10",
        ),
        (
            |input| {
                input.name = "别的名字".into();
                for at in [3, 7, 10] {
                    input.steps[at].name = "改过".into();
                }
            },
            "名称、步骤 4、8等",
            "step-3",
        ),
    ];
    for (change, said, place) in cases {
        let step = |at| {
            let prompt = format!("第 {at} 件事");
            crate::store::agent_step(format!("step-{at}"), prompt, Some(LiliaPermissionMode::Ask))
        };
        let steps: Vec<_> = (0..12).map(step).collect();
        let mut page = Page::open_automations();
        let saved = page.automation("巡检", |input| input.steps = steps.clone());
        page.edit(&saved);
        page.type_into(target_ids::AUTOMATION_PROMPT, "我写的");
        page.automation("巡检", |input| {
            input.id = Some(saved.id.clone());
            input.steps = steps;
            change(input);
        });
        page.click(target_ids::AUTOMATION_SAVE);
        let toast = page.toast();
        assert_eq!(toast, format!("别处的修改已合并：{said}。请查看后再保存"));
        let target = if place.starts_with("step-") {
            target_ids::automation_step_target_id(place)
        } else {
            place.to_owned()
        };
        assert!(page.is_in_view(&target), "{said}");
    }
}

#[test]
fn a_run_does_not_hold_up_what_the_user_already_saw() {
    let mut page = Page::open_automations();
    let saved = page.automation("巡检", |_| {});
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
    page.automation("巡检", |input| {
        input.id = Some(saved.id.clone());
        input.cost_limit_cents = Some(900);
    });
    let run = |page: &mut Page| {
        page.with_harness(|harness| harness.run_automation_now(&saved.id).unwrap());
        page.desk.send(AutomationMsg::Reload);
        page.handle_program_messages();
    };
    let shown_at = page
        .desk
        .store()
        .project_page()
        .automations()
        .shown_first_at();
    run(&mut page);
    assert_eq!(shown_at.get_untracked(), None);
    page.click(target_ids::AUTOMATION_SAVE);
    page.look();
    run(&mut page);
    assert!(!page.is_shown(target_ids::AUTOMATION_CONFLICT));
    page.click(target_ids::AUTOMATION_SAVE);
    assert!(!page.is_editing());
}

#[test]
fn a_new_automation_that_could_not_be_saved_is_still_called_so() {
    let mut page = Page::open_automations();
    let other = page.other_project();
    let step = |id: &str| crate::store::agent_step(id.into(), format!("{id} 的指令"), None);
    let saved = page.automation("巡检", |input| input.steps = vec![step("a"), step("b")]);
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_PROMPT, "我写的");
    page.choose(target_ids::AUTOMATION_PROJECT, &other);
    page.automation("巡检", |input| {
        input.id = Some(saved.id.clone());
        input.steps = vec![step("b")];
    });
    let label = page.name(target_ids::AUTOMATION_SAVE);
    page.with_harness(|harness| {
        let id = lilia_contracts::ProjectId::new(&other).unwrap();
        harness.delete_project(&id).unwrap();
    });
    page.click(target_ids::AUTOMATION_SAVE);
    assert!(page.is_editing());
    assert_eq!(page.saved_automations().len(), 1);
    assert_eq!(page.name(target_ids::AUTOMATION_SAVE), label);
}

#[test]
fn a_held_enter_does_not_save_what_was_just_merged() {
    let mut window = Conversation::open(Vec::new());
    let harness = window.running.host.program().state.inner.harness_arc();
    let project = harness.read().unwrap().list_projects().unwrap()[0]
        .id
        .clone();
    let save = |id: Option<String>, cents| {
        let mut input = hourly("巡检");
        input.id = id;
        input.project_id = Some(project.as_str().into());
        input.cost_limit_cents = Some(cents);
        harness.read().unwrap().save_automation(input).unwrap()
    };
    let saved = save(None, 100);
    let page = window.running.store(WindowId::PRIMARY).project_page();
    let automations = page.automations();
    let project_id = project.as_str().to_owned();
    let main = WindowId::PRIMARY;
    let running = &mut window.running;
    let is_read = |cents| {
        let all = automations.all().get_untracked();
        all.iter().any(|one| one.cost_limit_cents == Some(cents))
    };
    let id = saved.id.clone();
    running.send(main, ProjectPageMsg::Open(project_id));
    running.send(main, AutomationMsg::Select(id.clone()));
    running.send(main, AutomationMsg::Reload);
    running.turn_until("the automation is read", |_| is_read(100));
    running.send(main, AutomationMsg::Edit(id.clone()));
    automations.draft().name().set("每日巡检".into());
    save(Some(id), 200);
    running.send(main, AutomationMsg::Reload);
    running.turn_until("the change is read", |_| is_read(200));
    running.turn_until("the button is there", |running| {
        running.is_mounted(main, target_ids::AUTOMATION_SAVE)
    });
    automations.shown_first_at().set(None);
    let button = running.node(main, target_ids::AUTOMATION_SAVE);
    let host = &mut window.running.host;
    let focused = host.with_document_mut(WindowId::PRIMARY, |document| {
        let id = document.document();
        document.context_mut().focus_node(id, button.unwrap())
    });
    focused.unwrap().unwrap().unwrap();
    window.press("Enter", false);
    window.running.turn_until("the change is merged", |_| {
        automations.draft().cost_limit().get_untracked() == "2.00"
    });
    automations.shown_first_at().set(None);
    for _ in 0..5 {
        window.press("Enter", true);
    }
    window.running.turn_for(Duration::from_millis(100));
    assert!(automations.editor_open().get_untracked());
    assert!(automations.draft().saving().get_untracked().is_none());
    window.press("Enter", false);
    window.running.turn_until("it is saved", |running| {
        let automations = running
            .store(WindowId::PRIMARY)
            .project_page()
            .automations();
        !automations.editor_open().get_untracked()
    });
}

#[test]
fn a_step_has_the_permission_of_its_conversation_only_while_it_is_not_there() {
    let [read_only, bypass] = [LiliaPermissionMode::ReadOnly, LiliaPermissionMode::Bypass];
    for chooses in [false, true] {
        let mut page = Page::open_first(&answers(Vec::new()));
        page.show_tab(ProjectPageView::Automations);
        let conversation = page.conversation("巡检");
        let set_mode = |page: &Page, mode| {
            let id = ConversationId::new(&conversation).unwrap();
            page.with_harness(|harness| {
                harness
                    .set_conversation_lilia_permission_mode(&id, mode)
                    .unwrap();
            });
        };
        set_mode(&page, bypass);
        let saved = page.automation("巡检", |input| {
            input.conversation_id = Some(conversation.clone());
        });
        page.edit(&saved);
        // Lowered while the editor is open.
        set_mode(&page, read_only);
        add_agent(&mut page, "再看看", bypass);
        page.click(&target_ids::automation_step_target_id("agent"));
        let shown = page.name(target_ids::AUTOMATION_PERMISSION);
        assert!(shown.contains(permission_label(read_only)), "{shown}");
        if chooses {
            page.pick(
                target_ids::AUTOMATION_PERMISSION,
                permission_label(read_only),
            );
        }
        let steps = page.desk.store().project_page().automations().draft();
        let added = steps.steps().get_untracked()[1].id.clone();
        page.click(&target_ids::automation_step_menu_target_id(&added));
        page.click(&target_ids::automation_step_action_target_id(
            &added, "delete",
        ));
        page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
        page.click(target_ids::AUTOMATION_SAVE);
        let one = page.saved_automations().remove(0);
        assert_eq!(one.conversation_id.as_deref(), Some(&*conversation));
        assert_eq!(one.permission_mode, chooses.then_some(read_only));
    }
}

#[test]
fn another_kept_draft_does_not_keep_the_editor_open() {
    let mut page = Page::open_automations();
    page.fill_editor("第一个");
    page.desk.send(AutomationMsg::HideEditor);
    page.handle_program_messages();
    let saved = page.automation("巡检", |input| input.enabled = false);
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_PROMPT, "很长的新指令");
    page.with_harness(|harness| harness.delete_automation(&saved.id).unwrap());
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    page.desk.send(AutomationMsg::HideEditor);
    page.handle_program_messages();
    assert!(!page.is_editing());
    for _ in 0..2 {
        page.click(target_ids::AUTOMATIONS_NEW);
        page.click(target_ids::AUTOMATION_SAVE);
    }
    let mut names: Vec<_> = page
        .saved_automations()
        .into_iter()
        .map(|one| one.name)
        .collect();
    names.sort();
    assert_eq!(names, ["巡检", "第一个"]);
}

#[test]
fn a_step_that_leaves_its_conversation_may_do_no_more_than_there() {
    let [read_only, bypass] = [LiliaPermissionMode::ReadOnly, LiliaPermissionMode::Bypass];
    for change in ["step", "role", "project", "deleted", "closed and deleted"] {
        let mut page = Page::open_first(&answers(Vec::new()));
        page.show_tab(ProjectPageView::Automations);
        let here = page.project.as_str().to_owned();
        let conversation = page.conversation("巡检");
        page.with_harness(|harness| {
            let id = ConversationId::new(&conversation).unwrap();
            harness
                .set_conversation_lilia_permission_mode(&id, read_only)
                .unwrap();
            harness.set_global_lilia_permission_mode(bypass).unwrap();
        });
        let other = page.other_project();
        page.desk.send(ProjectPageMsg::Open(here.clone()));
        page.handle_program_messages();
        page.show_tab(ProjectPageView::Automations);
        let saved = page.automation("巡检", |input| {
            input.conversation_id = Some(conversation.clone());
            input.on_event = (change == "role").then_some(TaskEvent::Done);
        });
        let delete = |page: &mut Page| {
            page.with_harness(|harness| harness.delete_automation(&saved.id).unwrap());
            page.desk.send(AutomationMsg::Reload);
            page.handle_program_messages();
        };
        page.edit(&saved);
        match change {
            "step" => add_agent(&mut page, "再看看", read_only),
            "role" => page.pick(target_ids::AUTOMATION_ROLE, ProductRole::Review.label()),
            "project" => page.choose(target_ids::AUTOMATION_PROJECT, &other),
            "deleted" => delete(&mut page),
            _ => {
                page.type_into(target_ids::AUTOMATION_NAME, "每日巡检");
                page.desk.send(AutomationMsg::HideEditor);
                delete(&mut page);
                page.click(target_ids::AUTOMATIONS_NEW);
            }
        }
        let shown = if change == "step" {
            // It is collapsed.
            page.name(&target_ids::automation_step_target_id("agent"))
        } else {
            page.name(target_ids::AUTOMATION_PERMISSION)
        };
        assert!(
            shown.contains(permission_label(read_only)),
            "{change}: {shown}"
        );
        page.click(target_ids::AUTOMATION_SAVE);
        let one = page.saved_automations().remove(0);
        let stored = match one.steps.first() {
            Some(step) => step_permission(agent_of(step)),
            None => one.permission_mode,
        };
        assert_eq!(stored, Some(read_only), "{change}");
    }
}

#[test]
fn an_automation_says_that_its_conversation_is_archived() {
    let mut page = Page::open_automations();
    let conversation = page.conversation("巡检");
    let saved = page.automation("巡检", |input| {
        input.conversation_id = Some(conversation.clone());
    });
    page.select_automation(&saved);
    let store = page.desk.store();
    let archived = || untrack(|| archived_part(store, &saved));
    assert_eq!(archived(), None);
    for is_archived in [true, false] {
        let cx = page.desk.document.context_mut();
        let app = &mut page.desk.app;
        app.toggle_archive_conversation(WindowId::PRIMARY, cx, &conversation)
            .unwrap();
        let expected = is_archived.then_some(ArchivedPart::Conversation);
        assert_eq!(archived(), expected);
    }
}

#[test]
fn a_step_says_which_permission_it_has_without_its_own() {
    let mut page = Page::open_first(&answers(Vec::new()));
    page.show_tab(ProjectPageView::Automations);
    let store = page.desk.store();
    let said =
        |automation: &AutomationSpec| untrack(|| automation_permission(store, automation)).unwrap();
    let old = page.automation("旧", |_| {});
    let asks = said(&old);
    page.edit(&old);
    assert!(page.name(target_ids::AUTOMATION_PERMISSION).contains(&asks));
    page.desk.send(AutomationMsg::CancelEditor);
    let cx = page.desk.document.context_mut();
    let app = &mut page.desk.app;
    app.set_conversation_permission_mode(WindowId::PRIMARY, cx, "bypass")
        .unwrap();
    assert_ne!(said(&old), asks);
    // From its first run on it has a conversation, which says what it may do.
    page.with_harness(|harness| harness.turn_executor().run_automation_now(&old.id).unwrap());
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    let ran = page.saved_automations().remove(0);
    let of_conversation = said(&ran);
    page.edit(&ran);
    assert!(
        page.name(target_ids::AUTOMATION_PERMISSION)
            .contains(&of_conversation)
    );
    // Every run has new conversations with another step, but may do no more there.
    page.click(target_ids::AUTOMATION_ADD_STEP);
    page.click(&target_ids::automation_new_step_target_id("Agent"));
    page.click(&target_ids::automation_step_target_id("agent"));
    let mode = page.with_harness(|harness| {
        let id = ConversationId::new(ran.conversation_id.as_ref().unwrap()).unwrap();
        harness.conversation_lilia_permission_mode(&id)
    });
    let taken = page.name(target_ids::AUTOMATION_PERMISSION);
    assert!(taken.contains(permission_label(mode)), "{taken}");
}

#[test]
fn nothing_can_be_decided_until_the_run_is_shown_as_it_is_now() {
    let mut page = Page::open_first(&answers(Vec::new()));
    page.flow();
    let inbox = page.desk.app.run_in_background();
    page.desk.layout();
    page.click(target_ids::RUN_SEND_BACK);
    page.type_into(target_ids::RUN_COMMENT, "改这里");
    page.click(target_ids::RUN_SEND_COMMENT);
    let recorded = inbox.recv_timeout(Duration::from_secs(20)).unwrap();
    let cx = page.desk.document.context_mut();
    let app = &mut page.desk.app;
    app.process_desktop_message(WindowId::PRIMARY, cx, None, recorded)
        .unwrap();
    page.desk.layout();
    let automations = page.desk.store().project_page().automations();
    // The new list can be there already.
    if !automations.changing().get_untracked().is_empty() {
        assert!(page.desk.try_click(target_ids::RUN_APPROVE)["ok"] != true);
    }
    page.settle(&inbox);
    // The comment was used.
    assert!(automations.late_comments().get_untracked().is_empty());
    page.click(target_ids::RUN_APPROVE);
    page.settle(&inbox);
    assert_eq!(page.shown_run().status, ProductWorkflowRunStatus::Completed);
}

#[test]
fn a_comment_stays_when_the_run_goes_on_without_it() {
    let mut page = Page::open_first(&answers(Vec::new()));
    page.flow();
    page.click(target_ids::RUN_SEND_BACK);
    page.type_into(target_ids::RUN_COMMENT, "写了很久的意见");
    let run = page.shown_run();
    let (step, attempt) = crate::store::current_step(&run).unwrap();
    // Somebody else sends it back, and it comes back to the same step.
    page.with_harness(|harness| {
        let back = RunDecision::SendBack("先改别的".into());
        let executor = harness.turn_executor();
        executor
            .decide_run(&run.id, &step.step_id, attempt.number, &back)
            .unwrap();
        executor.execute_run(&run.id).unwrap();
    });
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    assert!(!page.is_shown(target_ids::RUN_COMMENT));
    assert!(!page.toast().is_empty());
    page.click(target_ids::RUN_SEND_BACK);
    page.click(target_ids::RUN_SEND_COMMENT);
    let run = page.shown_run();
    let sent = page.with_harness(|harness| {
        let run = harness
            .product_store()
            .get_workflow_run(&run.id)
            .unwrap()
            .unwrap();
        run.steps
            .iter()
            .any(|step| step.comment.as_deref() == Some("写了很久的意见"))
    });
    assert!(sent);
}

#[test]
fn a_comment_stays_until_something_is_decided_about_its_step() {
    let mut page = Page::open_first(&answers(Vec::new()));
    page.show_tab(ProjectPageView::Automations);
    let saved = page.automation("两次确认", |input| {
        let look = crate::store::agent_step("look".into(), "看看".into(), None);
        let mut steps = vec![look, confirm_step("one"), confirm_step("two")];
        for step in &mut steps[1..] {
            if let WorkflowAction::Confirm(confirm) = &mut step.action {
                confirm.send_back_to = Some("look".into());
            }
        }
        input.steps = steps;
    });
    page.select_automation(&saved);
    page.click(target_ids::AUTOMATION_RUN_NOW);
    let runs = page.desk.store().project_page().automations().runs();
    let id = runs.get_untracked()[0].id.as_str().to_owned();
    page.desk.send(AutomationMsg::ShowRun(id));
    page.handle_program_messages();
    page.click(target_ids::RUN_SEND_BACK);
    page.type_into(target_ids::RUN_COMMENT, "第一处的意见");
    page.click(target_ids::RUN_MENU);
    page.click(target_ids::RUN_CHANGE_LIMIT);
    page.type_into(target_ids::RUN_LIMIT, "9");
    page.click(target_ids::RUN_SAVE_LIMIT);
    assert_eq!(page.shown_run().cost_limit_cents, Some(900));
    let comments = page.desk.store().project_page().automations().comments();
    let written = || comments.get_untracked().into_values().collect::<Vec<_>>();
    assert_eq!(written(), ["第一处的意见"]);

    // Somebody else approves, and the next step asks.
    let run = page.shown_run();
    let (step, attempt) = crate::store::current_step(&run).unwrap();
    page.with_harness(|harness| {
        let executor = harness.turn_executor();
        executor
            .decide_run(
                &run.id,
                &step.step_id,
                attempt.number,
                &RunDecision::Approve,
            )
            .unwrap();
        executor.execute_run(&run.id).unwrap();
    });
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    page.click(target_ids::RUN_SEND_BACK);
    assert_eq!(written(), [""]);
}

#[test]
fn an_automation_that_ran_once_is_on_again_with_another_time() {
    let mut page = Page::open_automations();
    let later = 4_000_000_000_000 / 60_000 * 60_000;
    let saved = page.automation("一次", |input| input.once_at_ms = Some(later));
    let is_on = |page: &Page| page.saved_automations()[0].enabled;
    page.with_harness(|harness| harness.toggle_automation(&saved.id, false).unwrap());
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    // The user switched it off before.
    page.edit(&saved);
    page.type_into(target_ids::AUTOMATION_TIME, "10:10");
    page.click(target_ids::AUTOMATION_SAVE);
    assert!(!is_on(&page));
    let stored = page.saved_automations().remove(0);
    let ran = AutomationSpec {
        once_at_ms: Some(1_000),
        ..stored
    };
    assert!(!is_on_after_save(&ran, ran.once_at_ms, later));
    assert!(is_on_after_save(&ran, Some(later + 1), later));
    assert!(is_on_after_save(&ran, None, later));
}

#[test]
fn the_limit_stays_in_hand_while_the_run_goes_on() {
    let mut page = Page::open_first(&answers(Vec::new()));
    page.flow();
    let mut run = page.shown_run();
    run.spent_usd = 1.0;
    page.show_runs(vec![run.clone()]);
    page.click(target_ids::RUN_MENU);
    page.click(target_ids::RUN_CHANGE_LIMIT);
    page.desk.layout();
    page.desk.layout();
    assert!(page.is_focused(target_ids::RUN_LIMIT));
    page.type_into(target_ids::RUN_LIMIT, "1.10");
    run.spent_usd = 1.2;
    page.show_runs(vec![run.clone()]);
    assert!(page.is_focused(target_ids::RUN_LIMIT));
    page.desk.try_click(target_ids::RUN_SAVE_LIMIT);
    page.handle_program_messages();
    let limit = |page: &Page| {
        let stored = page.with_harness(|harness| harness.run_view(&run.id).unwrap());
        stored.unwrap().cost_limit_cents
    };
    assert_eq!(limit(&page), Some(1_000));
    page.type_into(target_ids::RUN_LIMIT, "1.30");
    page.click(target_ids::RUN_SAVE_LIMIT);
    assert_eq!(limit(&page), Some(130));
}

#[test]
fn what_to_change_is_written_in_view_of_a_low_window() {
    let mut page = Page::open_first(&answers(Vec::new()));
    page.desk.viewport = Size::new(560, 480);
    page.flow();
    page.click(target_ids::RUN_SEND_BACK);
    page.desk.layout();
    page.desk.layout();
    assert!(page.is_focused(target_ids::RUN_COMMENT));
    for target in [target_ids::RUN_COMMENT, target_ids::RUN_CANCEL_COMMENT] {
        assert!(page.is_in_view(target), "{target}");
    }
    // Something else about the run changes while the user writes.
    let mut run = page.shown_run();
    run.spent_usd += 1.0;
    page.show_runs(vec![run]);
    assert!(page.is_focused(target_ids::RUN_COMMENT));
}

#[test]
fn a_run_that_is_over_is_read_once_but_its_task_keeps_its_name() {
    let mut page = Page::open_first(&answers(Vec::new()));
    let task = page.flow();
    page.click(target_ids::RUN_APPROVE);
    let id = page.shown_run().id;
    let runs = page.desk.store().project_page().automations().runs();
    runs.update(|runs| runs[0].name = String::from("读过的"));
    let title = TaskPatch {
        title: Some("新入口".into()),
        ..TaskPatch::default()
    };
    page.change(&task.id, TaskChange::Edit(title));
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    let run = page.shown_run();
    assert_eq!(run.name, "读过的");
    assert_eq!(run.task.unwrap().title, "新入口");
    // One that goes on is read again.
    page.flow();
    runs.update(|runs| runs[0].name = String::from("读过的"));
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    assert_ne!(page.shown_run().id, id);
    assert_ne!(page.shown_run().name, "读过的");
}

#[test]
fn a_run_of_a_deleted_task_can_only_be_ended() {
    let mut page = Page::open_first(&answers(Vec::new()));
    let task = page.flow();
    let run = page.shown_run();
    page.change(&task.id, TaskChange::Delete);
    page.show_tab(ProjectPageView::Automations);
    page.desk
        .send(AutomationMsg::ShowRun(run.id.as_str().into()));
    page.desk.send(AutomationMsg::Reload);
    page.handle_program_messages();
    assert!(!page.is_shown(target_ids::RUN_APPROVE));
    assert!(!page.is_shown(target_ids::RUN_SEND_BACK));
    page.click(target_ids::AUTOMATION_STOP);
    page.desk.send(ShellMsg::ConfirmPendingAction);
    page.handle_program_messages();
    let ended = page.shown_run().status;
    assert_eq!(ended, ProductWorkflowRunStatus::Cancelled);
}

#[test]
fn what_is_gone_is_said_when_it_is_used() {
    let mut page = Page::open_first(&answers(Vec::new()));
    page.flow();
    let run = page.shown_run();
    let step = &run.steps[0];
    let conversation = step.attempt.clone().unwrap().conversation_id.unwrap();
    page.with_harness(|harness| harness.delete_conversation(&conversation).unwrap());
    let rows = page.desk.store().shell().conversations();
    rows.update(|rows| rows.retain(|row| row.id != conversation.as_str()));
    let open = target_ids::run_conversation_target_id(run.id.as_str(), &step.step_id);
    page.click(&open);
    assert_eq!(page.toast(), "会话已被删除");
    assert!(!page.is_shown(&open));

    let saved = page.automation("巡检", |input| input.enabled = false);
    page.with_harness(|harness| harness.delete_automation(&saved.id).unwrap());
    let id = saved.id;
    page.desk
        .send(AutomationMsg::SetEnabled { id, enabled: true });
    page.handle_program_messages();
    assert_eq!(page.toast(), "自动化已不存在");
}

#[test]
fn automations_fit_wide_and_narrow_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open_automations();
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let mut shot = |page: &mut Page, step: &str, name: &str| {
        page.handle_program_messages();
        page.desk.layout();
        snapshot(
            &mut page.desk,
            &mut snapshots,
            "LILIA_AUTOMATION_SNAPSHOT_DIR",
            &format!("automations-{step}-{name}"),
        );
    };
    let themes = [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ];
    page.desk.viewport = Size::new(1280, 800);
    for (name, theme) in themes {
        page.set_theme(theme);
        shot(&mut page, "empty", name);
    }
    let now = page.desk.store().shell().now_unix_ms();
    now.set(1_790_000_000_000);
    let project = page.project.as_str().to_owned();
    let add = |page: &mut Page, name: &str, rule: Option<&str>, here: bool, enabled: bool| {
        page.automation(name, |input| {
            input.cron_expr = rule.map(str::to_owned);
            input.project_id = here.then(|| project.clone());
            input.enabled = enabled;
            input.cost_limit_cents = Some(200);
            input.permission_mode = Some(LiliaPermissionMode::AutoEdit);
        })
    };
    let nightly = add(&mut page, "夜间依赖检查", Some("0 2 * * *"), true, true);
    let release = add(&mut page, "发布前检查", Some("0 9 * * 1-5"), true, true);
    let long = "汇总所有仍在直接写入数据库的旧调用方并整理成一份可以直接执行的清单";
    let report = add(&mut page, long, None, false, true);
    let off = add(&mut page, "每周整理", Some("0 18 * * 5"), true, false);
    let conversation = page.conversation("夜间依赖检查");
    let mut failed = run_of(
        &release,
        "run-2",
        ProductWorkflowRunStatus::Failed,
        Some(&conversation),
    );
    failed.steps[0].attempt.as_mut().unwrap().error = Some("模型服务没有响应".into());
    let mut runs = vec![
        run_of(
            &nightly,
            "run-1",
            ProductWorkflowRunStatus::Running,
            Some(&conversation),
        ),
        failed,
        run_of(
            &report,
            "run-3",
            ProductWorkflowRunStatus::Interrupted,
            None,
        ),
    ];
    for (at, days) in [1_i64, 2, 30].into_iter().enumerate() {
        let id = format!("run-old-{at}");
        let mut old = run_of(
            &nightly,
            &id,
            ProductWorkflowRunStatus::Completed,
            Some(&conversation),
        );
        old.started_at -= days * 86_400_000;
        old.finished_at = Some(old.started_at + 192_000);
        runs.push(old);
    }
    for (name, theme) in themes {
        page.set_theme(theme);
        page.desk.viewport = Size::new(1280, 800);
        page.show_runs(runs.clone());
        page.desk.send(AutomationMsg::Select(String::new()));
        shot(&mut page, "list", name);
        page.select_automation(&nightly);
        shot(&mut page, "detail", name);
        page.select_automation(&release);
        shot(&mut page, "failed", name);
        page.select_automation(&report);
        shot(&mut page, "follows", name);
        page.desk.send(AutomationMsg::Edit(nightly.id.clone()));
        shot(&mut page, "edit", name);
        page.type_into(target_ids::AUTOMATION_NAME, "夜间检查");
        let all = page.desk.store().project_page().automations().all();
        let saved = all.get_untracked();
        all.update(|all| all.retain(|one| one.id != nightly.id));
        for (width, height) in [(1280, 800), (560, 480)] {
            page.desk.viewport = Size::new(width, height);
            shot(&mut page, &format!("edit-deleted-{width}"), name);
        }
        all.set(saved.clone());
        let change = |all: &mut Vec<AutomationSpec>| {
            let one = all.iter_mut().find(|one| one.id == nightly.id);
            one.unwrap().skip_missed ^= true;
        };
        all.update(change);
        for (width, height) in [(1280, 800), (560, 480)] {
            page.desk.viewport = Size::new(width, height);
            shot(&mut page, &format!("edit-changed-{width}"), name);
        }
        page.desk.viewport = Size::new(1280, 800);
        page.type_into(target_ids::AUTOMATION_PROMPT, "检查依赖并写下结果");
        all.update(|all| {
            let one = all.iter_mut().find(|one| one.id == nightly.id);
            let other = Some(LiliaPermissionMode::Ask);
            one.unwrap().steps = vec![crate::store::agent_step("other".into(), "看".into(), other)];
        });
        for (width, height) in [(1280, 800), (560, 480)] {
            page.desk.viewport = Size::new(width, height);
            shot(&mut page, &format!("edit-conflict-{width}"), name);
        }
        all.set(saved);
        page.desk.viewport = Size::new(1280, 800);
        page.desk.send(AutomationMsg::CancelEditor);
        page.desk.send(AutomationMsg::Edit(off.id.clone()));
        let days = page.desk.store().project_page().automations().draft();
        let days = days.schedule().weekdays();
        days.set([1, 2, 3, 5, 6, 7].into());
        shot(&mut page, "edit-weekly", name);
        page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::Every.label());
        shot(&mut page, "edit-every", name);
        page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::Custom.label());
        page.type_into(target_ids::AUTOMATION_RULE, "0 9 1");
        page.type_into(target_ids::AUTOMATION_TIMEZONE, "Mars");
        shot(&mut page, "edit-custom", name);
        let long = "检查一件事，写下结果。\n".repeat(8);
        page.type_into(target_ids::AUTOMATION_PROMPT, &long);
        for (width, height) in [(1280, 720), (1280, 600), (900, 540), (560, 480)] {
            page.desk.viewport = Size::new(width, height);
            shot(&mut page, &format!("edit-{width}x{height}"), name);
        }
        page.desk.send(AutomationMsg::CancelEditor);
        page.desk.send(AutomationMsg::Select(String::new()));
        for width in [560, 640, 680] {
            page.desk.viewport = Size::new(width, 540);
            shot(&mut page, &format!("list-{width}"), name);
        }
        page.desk.viewport = Size::new(760, 700);
        page.select_automation(&nightly);
        shot(&mut page, "narrow-detail", name);
        page.desk.send(AutomationMsg::Edit(nightly.id.clone()));
        shot(&mut page, "narrow-edit", name);
        page.desk.send(AutomationMsg::CancelEditor);
        page.desk.send(AutomationMsg::Select(String::new()));
        shot(&mut page, "narrow-list", name);
    }
}

/// Set `LILIA_AUTOMATION_SNAPSHOT_DIR` to keep the images.
#[test]
fn agents_and_the_limit_of_the_flow_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open_automations();
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, display_name) in [
        ("careful-review", Some("代码审查")),
        ("review-fast", Some("代码审查")),
        ("test-runner", Some("测试执行")),
        ("docs-writer", None),
        ("old-helper", Some("旧助手")),
    ] {
        page.save_agent(name, display_name);
    }
    let step = |id: &str, prompt: &str, name: Option<&str>| {
        let mode = Some(LiliaPermissionMode::AutoEdit);
        let mut step = crate::store::agent_step(id.into(), prompt.into(), mode);
        if let WorkflowAction::Agent(agent) = &mut step.action {
            agent.agent = name.map(str::to_owned);
        }
        step
    };
    let tests = page.automation("每天整理失败的测试", |input| {
        input.cron_expr = Some("0 9 * * *".into());
        input.steps = vec![
            step("find", "运行全部测试，找出失败的原因", Some("test-runner")),
            step("fix", "修复并重新运行失败的测试", None),
        ];
    });
    let gone = page.automation("每周整理文档", |input| {
        input.cron_expr = Some("0 9 * * 1".into());
        input.steps = vec![
            step("look", "看看哪些文档过时了", None),
            step("write", "更新过时的文档", Some("old-helper")),
        ];
    });
    let store = page.desk.store();
    page.with_harness(|harness| {
        lilia_harness::delete_custom_profile(harness.paths(), "old-helper").unwrap()
    });
    page.desk.app.sync_custom_profiles(store);
    let settings = |page: &mut Page, section| {
        let (app, cx) = (&mut page.desk.app, page.desk.document.context_mut());
        app.select_tab(WindowId::PRIMARY, cx, crate::store::WorkbenchTab::Settings)
            .unwrap();
        app.select_settings_section(WindowId::PRIMARY, cx, section)
            .unwrap();
    };
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        for (width, height) in [(1280, 800), (560, 800)] {
            page.set_theme(theme);
            page.desk.viewport = Size::new(width, height);
            let mut shot = |page: &mut Page, step: &str| {
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_AUTOMATION_SNAPSHOT_DIR",
                    &format!("agents-{step}-{width}-{name}"),
                );
            };
            page.show();
            page.show_tab(ProjectPageView::Automations);
            page.desk.layout();
            page.edit(&tests);
            shot(&mut page, "edit");
            page.click(target_ids::AUTOMATION_AGENT);
            shot(&mut page, "choose");
            page.route("Escape", false);
            page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::TaskDone.label());
            shot(&mut page, "edit-task");
            page.desk.send(AutomationMsg::CancelEditor);
            page.edit(&gone);
            shot(&mut page, "edit-gone");
            page.desk.send(AutomationMsg::CancelEditor);
            page.desk.send(AutomationMsg::Select(gone.id.clone()));
            shot(&mut page, "detail-gone");
            settings(&mut page, crate::store::SettingsSection::Permissions);
            shot(&mut page, "settings-limit");
            store
                .settings()
                .advanced_subtab()
                .set(String::from("profiles"));
            settings(&mut page, crate::store::SettingsSection::Advanced);
            shot(&mut page, "settings-list");
            let cx = page.desk.document.context_mut();
            let app = &mut page.desk.app;
            app.edit_custom_profile_action(WindowId::PRIMARY, cx, "careful-review")
                .unwrap();
            shot(&mut page, "settings-agent");
        }
    }
}

/// Set `LILIA_AUTOMATION_SNAPSHOT_DIR` to keep the images.
#[test]
fn runs_steps_and_roles_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let answers = answers(vec!["修改 6 个文件"]);
    let mut page = Page::open_first(&answers);
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let mut shot = |page: &mut Page, step: &str, name: &str| {
        page.handle_program_messages();
        page.desk.layout();
        snapshot(
            &mut page.desk,
            &mut snapshots,
            "LILIA_AUTOMATION_SNAPSHOT_DIR",
            &format!("flow-{step}-{name}"),
        );
    };
    page.show_tab(ProjectPageView::Automations);
    let fix = |id: &str, prompt: &str, mode: LiliaPermissionMode| {
        crate::store::agent_step(id.into(), prompt.into(), Some(mode))
    };
    let failed_tests = page.automation("每天整理失败的测试", |input| {
        input.cron_expr = Some("0 9 * * *".into());
        input.cost_limit_cents = Some(500);
        let mut steps = vec![fix(
            "find",
            "运行全部测试。有失败时找出原因，写成简短的说明，不要修改代码。",
            LiliaPermissionMode::Ask,
        )];
        for kind in [StepKind::Condition, StepKind::Confirm, StepKind::Wait] {
            let step = crate::store::new_step(kind, &steps, false).unwrap();
            steps.push(step);
        }
        if let WorkflowAction::Confirm(confirm) = &mut steps[2].action {
            confirm.question = "要不要修复？".into();
        }
        let fixed = "修复并重新运行失败的测试";
        steps.push(fix("fix", fixed, LiliaPermissionMode::AutoEdit));
        input.steps = steps;
    });
    page.automation("任务可以开始时通知并准备", |input| {
        input.on_event = Some(TaskEvent::Ready);
        input.steps = vec![
            fix("look", "看看任务", LiliaPermissionMode::ReadOnly),
            fix("prepare", "准备环境", LiliaPermissionMode::Ask),
        ];
    });
    page.automation("每周检查依赖更新", |input| {
        input.cron_expr = Some("0 9 * * 1".into());
        input.enabled = false;
    });
    let conversation = page.conversation("整理");
    let older = page.automation("任务完成后整理", |input| {
        input.on_event = Some(TaskEvent::Done);
        input.conversation_id = Some(conversation);
    });
    let task = page.flow();
    let mut confirm = page.shown_run();
    let now = page.desk.store().shell().now_unix_ms();
    now.set(1_790_000_000_000);
    let results = ["修改 6 个文件", "", "", "84 项通过"];
    let minutes = [12, 4, 0, 6];
    let mut at = START;
    confirm.started_at = START;
    confirm.spent_usd = 3.1;
    confirm.has_unpriced = false;
    confirm.cost_limit_cents = Some(1_000);
    for (at_step, step) in confirm.steps.iter_mut().enumerate() {
        let Some(attempt) = &mut step.attempt else {
            continue;
        };
        attempt.started_at = at;
        if attempt.finished_at.is_some() {
            at += minutes[at_step] * 60_000;
            attempt.finished_at = Some(at);
            attempt.result = results[at_step].into();
        }
    }
    let ended = |at: usize, status, waits_for, actions: &[RunAction]| {
        let mut run = confirm.clone();
        run.status = status;
        run.actions = actions.to_vec();
        for step in &mut run.steps[at + 1..] {
            step.attempt = None;
        }
        let attempt = run.steps[at].attempt.as_mut().unwrap();
        attempt.status = status;
        attempt.waits_for = waits_for;
        attempt.problems = None;
        attempt.result = String::new();
        attempt.finished_at = None;
        run
    };
    let waiting = ProductWorkflowRunStatus::Waiting;
    let interrupted = ProductWorkflowRunStatus::Interrupted;
    let every = [RunAction::Retry, RunAction::Skip, RunAction::End];
    let stopped = ended(3, interrupted, None, &every);
    let unclear = ended(1, waiting, Some(StepWait::UnclearResult), &every);
    let limit = ended(3, waiting, Some(StepWait::CostLimit), &every);
    let id = confirm.id.as_str().to_owned();
    let automations = page.desk.store().project_page().automations();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        page.set_theme(theme);
        page.desk.viewport = Size::new(1280, 800);
        page.show_tab(ProjectPageView::Automations);
        page.show_runs(vec![confirm.clone()]);
        page.desk.send(AutomationMsg::ShowRun(id.clone()));
        shot(&mut page, "run", name);
        page.click(target_ids::RUN_SEND_BACK);
        shot(&mut page, "send-back", name);
        page.click(target_ids::RUN_CANCEL_COMMENT);
        page.show_runs(vec![stopped.clone()]);
        shot(&mut page, "stopped", name);
        page.show_runs(vec![unclear.clone()]);
        shot(&mut page, "unclear", name);
        page.show_runs(vec![limit.clone()]);
        page.click(target_ids::RUN_RAISE_LIMIT);
        shot(&mut page, "limit", name);
        page.click(target_ids::RUN_CANCEL_LIMIT);
        page.desk.viewport = Size::new(560, 480);
        page.click(target_ids::RUN_RAISE_LIMIT);
        shot(&mut page, "low-limit", name);
        page.click(target_ids::RUN_CANCEL_LIMIT);
        page.show_runs(vec![confirm.clone()]);
        page.click(target_ids::RUN_SEND_BACK);
        page.desk.layout();
        shot(&mut page, "low-send-back", name);
        page.click(target_ids::RUN_CANCEL_COMMENT);
        page.desk.viewport = Size::new(760, 700);
        page.show_runs(vec![stopped.clone()]);
        shot(&mut page, "narrow-stopped", name);
        page.desk.viewport = Size::new(1280, 800);
        page.show_runs(vec![confirm.clone()]);

        page.select_automation(&failed_tests);
        shot(&mut page, "automation", name);
        page.desk.send(AutomationMsg::Edit(failed_tests.id.clone()));
        shot(&mut page, "edit", name);
        let open_step = automations.draft().open_step();
        for step in &failed_tests.steps[1..4] {
            open_step.set(step.id.clone());
            shot(&mut page, &format!("edit-{}", step.id), name);
        }
        page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::TaskReady.label());
        open_step.set("find".into());
        shot(&mut page, "edit-task", name);
        page.pick(target_ids::AUTOMATION_RHYTHM, Rhythm::Once.label());
        shot(&mut page, "edit-once", name);
        page.desk.viewport = Size::new(760, 700);
        shot(&mut page, "narrow-edit", name);
        page.desk.send(AutomationMsg::CancelEditor);
        page.desk.viewport = Size::new(1280, 800);

        page.edit(&older);
        page.pick(target_ids::AUTOMATION_ROLE, ProductRole::Review.label());
        let elsewhere = AutomationSpec {
            cost_limit_cents: Some(300),
            ..older.clone()
        };
        let all = automations.all();
        all.update(|all| {
            all.iter_mut()
                .filter(|one| one.id == older.id)
                .for_each(|one| *one = elsewhere.clone())
        });
        shot(&mut page, "edit-changed", name);
        page.desk.viewport = Size::new(560, 480);
        shot(&mut page, "low-edit-changed", name);
        page.desk.viewport = Size::new(1280, 800);
        page.desk.send(AutomationMsg::CancelEditor);
        page.desk.send(AutomationMsg::Reload);
        page.handle_program_messages();

        page.show_tab(ProjectPageView::Tasks);
        page.select(&task);
        let of_task = |agents| crate::store::TaskAgents {
            task: task.id.as_str().into(),
            agents,
        };
        let deleted = Some(lilia_harness::AgentProblem::ModelDeleted);
        let agents = page.desk.store().project_page().agents();
        agents.set(of_task(
            [
                (ProductRole::Review, ("代码审查".to_owned(), None)),
                (ProductRole::Test, ("测试执行".to_owned(), deleted)),
            ]
            .into(),
        ));
        page.show_runs(vec![confirm.clone()]);
        shot(&mut page, "task-running", name);
        page.show_runs(Vec::new());
        shot(&mut page, "task-idle", name);
        page.desk.click(target_ids::TASK_START);
        shot(&mut page, "task", name);
        page.desk.click(target_ids::TASK_START);
    }
}
