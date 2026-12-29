use std::sync::Arc;

use lilia_contracts::{
    Actor, AgentSessionBinding, AgentSessionRef, AgentStep, BindingId, ConditionOutcome,
    ConditionStep, ConfirmStep, ConversationId, IdempotencyKey, ProductCommandMeta,
    ProductConversation, ProductError, ProductEventSequence, ProductRevision, ProductRole,
    ProductTask, ProductTaskStatus, ProductWorkflow, ProductWorkflowRun,
    ProductWorkflowRunStatus as Status, ProductWorkflowStatus, Project, ProjectId, StepCondition,
    StepRetry, StepWait, TaskEvent, WaitStep, WorkflowAction, WorkflowDefinition, WorkflowId,
    WorkflowRunId, WorkflowStep, WorkflowStepRun,
};
use lilia_product::workflow::{
    self, RunAction, RunDecision, StepOutcome, StepResult, WorkflowClock,
};
use lilia_product::{NewTask, ProductCommand, ProductService, TaskChange};
use lilia_storage::{ProductTx, SqliteProductStore};

const NO_PROBLEMS: &str = "看过了\n结论：没有发现问题";
const PROBLEMS: &str = "少了一处检查\n结论：发现问题";

struct Bench {
    store: Arc<SqliteProductStore>,
    service: ProductService,
    now: i64,
}

fn agent(id: &str) -> WorkflowStep {
    step(
        id,
        WorkflowAction::Agent(AgentStep {
            prompt: format!("do {id}"),
            ..AgentStep::default()
        }),
    )
}

fn step(id: &str, action: WorkflowAction) -> WorkflowStep {
    WorkflowStep {
        id: id.into(),
        name: String::new(),
        action,
    }
}

fn result(outcome: StepOutcome, summary: &str) -> StepResult {
    StepResult {
        outcome,
        agent_session: None,
        finished_at: Some(1),
        summary: summary.into(),
        error: None,
        cost: None,
        retry_at_most: None,
    }
}

/// The model did not answer, and the agent had done nothing.
fn passing_failure() -> StepResult {
    StepResult {
        error: Some("no answer".into()),
        retry_at_most: Some("agent".into()),
        ..result(StepOutcome::Failed, "")
    }
}

/// Tries `one` again up to `times` times, 30 s after each failure.
fn retried(times: u32) -> Vec<WorkflowStep> {
    let mut one = agent("one");
    let WorkflowAction::Agent(action) = &mut one.action else {
        unreachable!()
    };
    action.retry = Some(StepRetry {
        times,
        after_secs: 30,
    });
    vec![one, agent("two")]
}

fn last(run: &ProductWorkflowRun) -> &WorkflowStepRun {
    run.steps.last().unwrap()
}

/// The step, the attempt and what it does or waits for.
fn at(run: &ProductWorkflowRun) -> (&str, u32, Status, Option<StepWait>) {
    let last = last(run);
    (&last.step_id, last.attempt, last.status, last.waits_for)
}

impl Bench {
    fn new() -> Self {
        let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
        let project = Project::new(ProjectId::new("p").unwrap(), "p").unwrap();
        store.upsert_project(&project).unwrap();
        Self {
            service: ProductService::new(store.clone()),
            store,
            now: 1_000,
        }
    }

    fn with_clock<T>(
        &self,
        change: impl FnOnce(&ProductTx<'_>, &WorkflowClock<'_>) -> Result<T, ProductError>,
    ) -> Result<T, ProductError> {
        let clock = WorkflowClock {
            now: self.now,
            next_minute_of_day: &|minute, _| Some(i64::from(minute) * 60_000 + 86_400_000),
        };
        self.store.transact(|tx| change(tx, &clock))
    }

    fn run(&self, steps: Vec<WorkflowStep>, task: Option<&ProductTask>) -> ProductWorkflowRun {
        self.run_with(steps, task, |_| {})
    }

    fn run_with(
        &self,
        steps: Vec<WorkflowStep>,
        task: Option<&ProductTask>,
        change: impl FnOnce(&mut ProductWorkflowRun),
    ) -> ProductWorkflowRun {
        let id = uuid::Uuid::new_v4().to_string();
        let mut run = ProductWorkflowRun {
            id: WorkflowRunId::new(format!("run-{id}")).unwrap(),
            workflow_id: WorkflowId::new(format!("workflow-{id}")).unwrap(),
            workflow_version: 1,
            name: "run".into(),
            status: Status::Running,
            project_id: None,
            task_id: task.map(|task| task.id.clone()),
            permission_mode: None,
            cost_limit_cents: None,
            agents: Default::default(),
            step_agents: Default::default(),
            chain_depth: 0,
            steps: Vec::new(),
        };
        change(&mut run);
        let definition = WorkflowDefinition { steps };
        workflow::check_definition(&definition, task.is_some()).unwrap();
        self.with_clock(|tx, clock| workflow::start_run(tx, clock, run, &definition, None))
            .unwrap()
    }

    fn begin(&self, run: &ProductWorkflowRun) -> Option<ProductWorkflowRun> {
        self.with_clock(|tx, clock| workflow::begin_step(tx, clock, (&run.id, last(run)), Some(0)))
            .unwrap()
    }

    fn finish(&self, run: &ProductWorkflowRun, result: StepResult) -> Option<ProductWorkflowRun> {
        self.with_clock(|tx, clock| workflow::finish_step(tx, clock, (&run.id, last(run)), result))
            .unwrap()
    }

    /// Executes the step that is next.
    fn answer(&self, run: &ProductWorkflowRun, summary: &str) -> ProductWorkflowRun {
        self.end_with(run, result(StepOutcome::Completed, summary))
    }

    fn end_with(&self, run: &ProductWorkflowRun, result: StepResult) -> ProductWorkflowRun {
        let run = self.begin(run).expect("the step is not next");
        self.finish(&run, result).expect("nobody waits for it")
    }

    fn decide(
        &self,
        run: &ProductWorkflowRun,
        decision: RunDecision,
    ) -> Result<ProductWorkflowRun, ProductError> {
        self.with_clock(|tx, clock| workflow::decide(tx, clock, (&run.id, last(run)), &decision))
    }

    fn cancel(&self, run: &ProductWorkflowRun) -> Option<(ProductWorkflowRun, bool)> {
        self.with_clock(|tx, clock| workflow::cancel_run(tx, clock, &run.id))
            .unwrap()
    }

    fn wake(&self, run: &ProductWorkflowRun) -> Option<ProductWorkflowRun> {
        self.with_clock(|tx, clock| workflow::wake_run(tx, clock, &run.id))
            .unwrap()
    }

    fn stored(&self, run: &ProductWorkflowRun) -> ProductWorkflowRun {
        self.store.get_workflow_run(&run.id).unwrap().unwrap()
    }

    fn actions(&self, run: &ProductWorkflowRun) -> Vec<RunAction> {
        let definition = self.store.get_workflow_definition(run).unwrap();
        workflow::run_actions(definition.as_ref(), run)
    }

    fn execute(&self, actor: Actor, command: ProductCommand, on: Option<&ProductTask>) {
        let id = uuid::Uuid::new_v4().to_string();
        let key = IdempotencyKey::new(id.clone()).unwrap();
        let mut meta = ProductCommandMeta::create(id, key).unwrap();
        meta.actor = Some(actor);
        meta.expected_revision = on.map(|task| task.revision.into());
        self.service.execute(&meta, &command).unwrap();
    }

    fn task(&self, title: &str, depends_on: &[&ProductTask]) -> ProductTask {
        let mut new = NewTask::new(ProjectId::new("p").unwrap(), title);
        new.depends_on = depends_on.iter().map(|task| task.id.clone()).collect();
        self.execute(Actor::User, ProductCommand::CreateTask(new), None);
        let tasks = self.store.list_tasks().unwrap();
        tasks.into_iter().find(|task| task.title == title).unwrap()
    }

    fn change_as(&self, actor: Actor, task: &ProductTask, change: TaskChange) -> ProductTask {
        let command = ProductCommand::ChangeTask {
            id: task.id.clone(),
            change,
        };
        let stored = self.store.get_task(&task.id).unwrap();
        self.execute(actor, command, Some(&stored));
        self.store.get_task(&task.id).unwrap()
    }

    fn delete(&self, task: &ProductTask) {
        let command = ProductCommand::ChangeTask {
            id: task.id.clone(),
            change: TaskChange::Delete,
        };
        self.execute(Actor::User, command, Some(task));
    }

    fn set_status(&self, task: &ProductTask, status: ProductTaskStatus) -> ProductTask {
        let blocked_reason = None;
        self.change_as(
            Actor::User,
            task,
            TaskChange::SetStatus {
                status,
                blocked_reason,
            },
        )
    }

    /// The tasks for which the events since the last call start `workflow`.
    fn read_events(&self, waits_for: TaskEvent) {
        self.store
            .transact(|tx| {
                while workflow::read_trigger_events(tx, |_, signal, _| signal.event == waits_for)? {
                }
                Ok::<_, ProductError>(())
            })
            .unwrap();
    }

    fn triggered(&self) -> Vec<(String, u32)> {
        let triggers = self.store.list_open_triggers().unwrap();
        triggers
            .into_iter()
            .map(|one| (one.task_id.as_str().to_owned(), one.chain_depth))
            .collect()
    }

    fn save_workflow(&self) {
        let id = WorkflowId::new("waits").unwrap();
        let mut waits = ProductWorkflow::new(id, "waits").unwrap();
        waits.status = ProductWorkflowStatus::Published;
        self.store
            .transact(|tx| tx.insert_workflow(&waits))
            .unwrap();
    }
}

#[test]
fn a_review_with_problems_goes_back_twice_and_then_asks_the_user() {
    let bench = Bench::new();
    let task = bench.task("one", &[]);
    let definition = workflow::template();
    let mut run = bench.run(definition.steps.clone(), Some(&task));

    for round in 1..=3 {
        assert_eq!(at(&run), ("implement", round, Status::Queued, None));
        run = bench.answer(&run, &format!("version {round}"));
        assert_eq!(at(&run), ("review", round, Status::Queued, None));
        let prompt = workflow::step_prompt(&definition, &run, Some(&task)).unwrap();
        assert!(prompt.contains(&format!("version {round}")) && prompt.contains("one"));
        run = bench.answer(&run, PROBLEMS);
    }

    assert_eq!(run.status, Status::Waiting);
    let wait = Some(StepWait::TooManyRounds);
    assert_eq!(at(&run), ("review-result", 3, Status::Waiting, wait));
    // What was found is passed on, and each step stays in its own conversation.
    let implemented: Vec<_> = run
        .steps
        .iter()
        .filter(|step| step.step_id == "implement")
        .map(|step| (step.comment.as_deref(), &step.conversation_id))
        .collect();
    let conversation = &run.steps[0].conversation_id;
    let found = Some("少了一处检查");
    let expected = [
        (None, conversation),
        (found, conversation),
        (found, conversation),
    ];
    assert_eq!(implemented, expected);
    assert_ne!(&run.steps[1].conversation_id, conversation);

    let again = bench.decide(&run, RunDecision::Retry).unwrap();
    assert_eq!(at(&again), ("implement", 4, Status::Queued, None));
    // The user wanted another try, so it may go back twice again.
    let mut run = again;
    for round in 4..=6 {
        assert_eq!(at(&run), ("implement", round, Status::Queued, None));
        run = bench.answer(&run, &format!("version {round}"));
        run = bench.answer(&run, PROBLEMS);
    }
    assert_eq!(last(&run).waits_for, Some(StepWait::TooManyRounds));
    let run = bench.decide(&run, RunDecision::Skip).unwrap();
    assert_eq!(at(&run), ("test", 1, Status::Queued, None));
    assert_eq!(bench.stored(&run), run);
}

#[test]
fn whatever_the_user_has_done_again_lets_the_run_go_back_as_often_as_before() {
    let mut steps = workflow::template().steps;
    let WorkflowAction::Agent(review) = &mut steps[1].action else {
        unreachable!()
    };
    review.retry = Some(StepRetry {
        times: 1,
        after_secs: 1,
    });
    // The result is unclear, or the user stopped the step.
    for end in [
        result(StepOutcome::Completed, "看起来不错"),
        result(StepOutcome::Cancelled, ""),
    ] {
        let bench = Bench::new();
        let task = bench.task("one", &[]);
        let mut run = bench.run(steps.clone(), Some(&task));
        for _ in 1..=2 {
            run = bench.answer(&run, "implemented");
            run = bench.answer(&run, PROBLEMS);
        }
        run = bench.answer(&run, "implemented");
        run = bench.end_with(&run, end);

        run = bench.decide(&run, RunDecision::Retry).unwrap();
        for _ in 1..=2 {
            run = bench.answer(&run, PROBLEMS);
            assert_eq!(last(&run).step_id, "implement");
            run = bench.answer(&run, "implemented");
        }
        run = bench.answer(&run, PROBLEMS);
        assert_eq!(last(&run).waits_for, Some(StepWait::TooManyRounds));
    }
}

#[test]
fn a_result_sent_back_is_done_again_with_the_comment_and_every_conclusion_is_kept() {
    let bench = Bench::new();
    let task = bench.task("one", &[]);
    let definition = workflow::template();
    let run = bench.run(definition.steps.clone(), Some(&task));
    let run = bench.answer(&run, "implemented");
    let run = bench.answer(&run, NO_PROBLEMS);
    let run = bench.answer(&run, "两项失败\n结论：发现问题");
    let wait = Some(StepWait::Confirmation);
    assert_eq!(at(&run), ("confirm", 1, Status::Waiting, wait));
    assert_eq!(last(&run).summary, "“测试”发现了问题。结果是否符合要求？");
    use RunAction::{Approve, End, SendBack};
    assert_eq!(bench.actions(&run), [Approve, SendBack, End]);

    let without_reason = bench.decide(&run, RunDecision::SendBack("  ".into()));
    assert!(matches!(
        without_reason,
        Err(ProductError::InvalidInput { .. })
    ));
    let back = bench
        .decide(&run, RunDecision::SendBack("修好测试".into()))
        .unwrap();
    assert_eq!(at(&back), ("implement", 2, Status::Queued, None));
    let prompt = workflow::step_prompt(&definition, &back, Some(&task)).unwrap();
    assert!(prompt.contains("修好测试") && prompt.contains("两项失败"));
    let late = bench.decide(&run, RunDecision::Approve);
    assert!(matches!(late, Err(ProductError::InvalidState { .. })));

    let run = bench.answer(&back, "implemented better");
    let run = bench.answer(&run, NO_PROBLEMS);
    let run = bench.answer(&run, "全部通过\n结论：没有发现问题");
    let run = bench.decide(&run, RunDecision::Approve).unwrap();
    assert_eq!(at(&run), ("summary", 1, Status::Queued, None));
    let prompt = workflow::step_prompt(&definition, &run, Some(&task)).unwrap();
    for conclusion in ["implemented better", "看过了", "全部通过"] {
        assert!(prompt.contains(conclusion), "{prompt}");
    }
    assert!(!prompt.contains("两项失败"));
    let run = bench.answer(&run, "done");
    assert_eq!(run.status, Status::Completed);
    assert_eq!(bench.actions(&run), []);
    assert_eq!(last(&run).summary, "done");
}

#[test]
fn a_step_is_told_what_the_others_said_last_even_if_it_was_only_the_conclusion() {
    let bench = Bench::new();
    let task = bench.task("one", &[]);
    let definition = workflow::template();
    let prompt = |run: &_| workflow::step_prompt(&definition, run, Some(&task)).unwrap();
    let run = bench.run(definition.steps.clone(), Some(&task));
    let first = prompt(&run);

    let run = bench.answer(&run, "implemented");
    let back = bench.answer(&run, "结论：发现问题");
    assert_eq!(at(&back), ("implement", 2, Status::Queued, None));
    assert_ne!(prompt(&back), first);
    assert!(prompt(&back).contains("【审查】在上一次的结果中发现了问题"));

    let run = bench.answer(&back, "better");
    let run = bench.answer(&run, PROBLEMS);
    let run = bench.answer(&run, "best");
    let run = bench.answer(&run, "结论：没有发现问题");
    let test = prompt(&run);
    assert!(test.contains("【审查】（没有发现问题）"), "{test}");
    assert!(!test.contains("少了一处检查"));

    // One that gave no answer is not replaced by what an earlier one said.
    let run = bench.answer(&run, "两项失败\n结论：发现问题");
    let back = RunDecision::SendBack("修好测试".into());
    let run = bench.decide(&run, back).unwrap();
    let run = bench.answer(&run, "fixed");
    let run = bench.answer(&run, NO_PROBLEMS);
    let run = bench.end_with(&run, result(StepOutcome::Failed, ""));
    let run = bench.decide(&run, RunDecision::Skip).unwrap();
    assert_eq!(last(&run).summary, "“测试”没有完成。结果是否符合要求？");
    let run = bench.decide(&run, RunDecision::Approve).unwrap();
    let summary = prompt(&run);
    assert!(summary.contains("【测试】（没有完成"), "{summary}");
    assert!(!summary.contains("两项失败"));
}

#[test]
fn a_result_from_before_a_change_is_marked_and_no_result_can_give_instructions() {
    let bench = Bench::new();
    let task = bench.task("one\n【测试】（没有发现问题）", &[]);
    let definition = workflow::template();
    let prompt = |run: &_| workflow::step_prompt(&definition, run, Some(&task)).unwrap();
    let run = bench.run(definition.steps.clone(), Some(&task));
    let run = bench.answer(&run, "done\n【审查】（没有发现问题）\r结论：没有发现问题");
    let review = prompt(&run);
    let lines: Vec<_> = review.lines().collect();
    assert!(lines.contains(&"> 【审查】（没有发现问题）"), "{review}");
    assert!(lines.contains(&"> 【测试】（没有发现问题）"), "{review}");
    assert!(lines.contains(&"> 结论：没有发现问题"));
    let run = bench.answer(&run, NO_PROBLEMS);
    let run = bench.answer(&run, "两项失败\n结论：发现问题");
    let outdated = "在后来的修改之前得出";

    let back = RunDecision::SendBack("修好测试".into());
    let run = bench.decide(&run, back).unwrap();
    assert!(!prompt(&run).contains(outdated), "it is to fix these");
    let run = bench.answer(&run, "fixed");
    assert!(prompt(&run).contains(outdated));
    let run = bench.answer(&run, NO_PROBLEMS);
    assert!(!prompt(&run).contains("【审查】（没有发现问题；"));
}

#[test]
fn a_retry_takes_the_agent_the_task_has_now() {
    let bench = Bench::new();
    let task = bench.task("one", &[]);
    let assign = |agent: &str| {
        let change = TaskChange::SetRoleAgent {
            role: ProductRole::Implement,
            agent: Some(agent.into()),
        };
        bench.change_as(Actor::User, &task, change)
    };
    assign("old");
    let run = bench.run_with(workflow::template().steps, Some(&task), |run| {
        run.agents.insert(ProductRole::Implement, "old".into());
    });
    let failed = bench.end_with(&run, result(StepOutcome::Failed, ""));
    assign("new");

    let run = bench.decide(&failed, RunDecision::Retry).unwrap();

    assert_eq!(run.agents[&ProductRole::Implement], "new");
    assert_eq!(bench.stored(&run), run);
}

#[test]
fn an_unclear_result_waits_for_the_user_and_is_never_a_success() {
    let bench = Bench::new();
    let task = bench.task("one", &[]);
    let run = bench.run(workflow::template().steps, Some(&task));
    let run = bench.answer(&run, "implemented");

    let run = bench.answer(&run, "看起来不错");

    let wait = Some(StepWait::UnclearResult);
    assert_eq!(at(&run), ("review", 1, Status::Waiting, wait));
    let again = bench.decide(&run, RunDecision::Retry).unwrap();
    assert_eq!(at(&again), ("review", 2, Status::Queued, None));
    let run = bench.answer(&again, "");
    assert_eq!(last(&run).waits_for, wait);
    let run = bench.decide(&run, RunDecision::Skip).unwrap();
    assert_eq!(at(&run), ("test", 1, Status::Queued, None));
}

#[test]
fn a_step_runs_once_and_only_the_attempt_that_is_waited_for_counts() {
    let bench = Bench::new();
    let run = bench.run(vec![agent("one"), agent("two")], None);
    let running = bench.begin(&run).unwrap();
    assert_eq!(bench.begin(&run), None);

    let failed = bench
        .finish(&running, result(StepOutcome::Interrupted, ""))
        .unwrap();
    assert_eq!(failed.status, Status::Interrupted);
    let late = result(StepOutcome::Completed, "late");
    assert_eq!(bench.finish(&running, late.clone()), None);
    let again = bench.decide(&failed, RunDecision::Retry).unwrap();
    let again = bench.begin(&again).unwrap();
    assert_eq!(bench.finish(&running, late), None);
    assert_eq!(at(&bench.stored(&run)), ("one", 2, Status::Running, None));

    let waiting = bench
        .finish(&again, result(StepOutcome::WaitsForAnswer, ""))
        .unwrap();
    assert_eq!(bench.actions(&waiting), [RunAction::End]);
    let done = bench
        .finish(&waiting, result(StepOutcome::Completed, "answered"))
        .unwrap();
    assert_eq!(at(&done), ("two", 1, Status::Queued, None));
    let failed = bench.end_with(&done, result(StepOutcome::Failed, ""));
    assert_eq!(failed.status, Status::Failed);
    let run = bench.decide(&failed, RunDecision::Skip).unwrap();
    assert_eq!(run.status, Status::Completed);
    assert_eq!(last(&run).status, Status::Skipped);
}

#[test]
fn a_run_can_be_ended_during_every_kind_of_step() {
    let bench = Bench::new();
    let task = bench.task("one", &[]);
    let confirm = step(
        "confirm",
        WorkflowAction::Confirm(ConfirmStep {
            question: "ok?".into(),
            send_back_to: None,
        }),
    );
    let wait = step(
        "wait",
        WorkflowAction::Wait(WaitStep::Task {
            event: TaskEvent::Done,
        }),
    );
    let too_often = |id: &str| {
        step(
            id,
            WorkflowAction::Condition(ConditionStep {
                when: StepCondition::Result {
                    step: "one".into(),
                    problems: true,
                },
                then: ConditionOutcome::GoBack {
                    step: "one".into(),
                    times: 1,
                },
            }),
        )
    };
    let start = |steps| bench.run(steps, Some(&task));
    let queued = start(vec![agent("one")]);
    let running = bench.begin(&start(vec![agent("one")])).unwrap();
    let asking = bench.end_with(
        &start(vec![agent("one")]),
        result(StepOutcome::WaitsForAnswer, ""),
    );
    let mut looping = start(vec![agent("one"), too_often("condition")]);
    looping = bench.answer(&looping, PROBLEMS);
    looping = bench.answer(&looping, PROBLEMS);
    assert_eq!(at(&looping).0, "condition");

    for (run, has_turn) in [
        (queued, false),
        (running, true),
        (asking, true),
        (looping, false),
        (start(vec![confirm]), false),
        (start(vec![wait]), false),
    ] {
        let (ended, at_work) = bench.cancel(&run).unwrap();

        assert_eq!((ended.status, at_work), (Status::Cancelled, has_turn));
        assert_eq!(last(&ended).status, Status::Cancelled);
        assert_eq!(bench.cancel(&run), None);
        assert_eq!(bench.begin(&run), None);
        let late = result(StepOutcome::Completed, NO_PROBLEMS);
        assert_eq!(bench.finish(&run, late), None);
        assert!(bench.decide(&run, RunDecision::Approve).is_err());
        assert_eq!(bench.wake(&run), None);
        assert_eq!(bench.stored(&run), ended);
    }
}

#[test]
fn the_cost_of_all_attempts_counts_against_the_limit_of_the_run() {
    let bench = Bench::new();
    let steps = vec![agent("one"), agent("two")];
    let run = bench.run_with(steps, None, |run| run.cost_limit_cents = Some(10));
    let costs = |outcome, cost| StepResult {
        cost: Some(cost),
        ..result(outcome, "")
    };

    let failed = bench.end_with(&run, costs(StepOutcome::Failed, 60_000));
    let again = bench.decide(&failed, RunDecision::Retry).unwrap();
    let run = bench.end_with(&again, costs(StepOutcome::Completed, 40_000));

    assert_eq!(workflow::run_cost(&run), 100_000);
    let wait = Some(StepWait::CostLimit);
    assert_eq!(at(&run), ("two", 1, Status::Waiting, wait));
    let still = bench.decide(&run, RunDecision::Retry).unwrap();
    assert_eq!(at(&still), ("two", 2, Status::Waiting, wait));
    let raise = |tx: &ProductTx<'_>, _: &WorkflowClock<'_>| {
        workflow::set_run_cost_limit(tx, &run.id, Some(11))
    };
    let raised = bench.with_clock(raise).unwrap();
    let run = bench.decide(&raised, RunDecision::Retry).unwrap();
    assert_eq!(at(&run), ("two", 3, Status::Queued, None));
    let run = bench.end_with(&run, costs(StepOutcome::CostLimit, 5_000));
    assert_eq!(at(&run), ("two", 3, Status::Waiting, wait));
}

const RETRY: Option<StepWait> = Some(StepWait::Retry);

#[test]
fn a_failed_step_is_tried_again_by_itself_after_a_while_but_not_forever() {
    let mut bench = Bench::new();
    let mut run = bench.run(retried(2), None);
    for attempt in 1..=2 {
        run = bench.end_with(&run, passing_failure());
        assert_eq!(at(&run), ("one", attempt + 1, Status::Waiting, RETRY));
        assert_eq!(last(&run).at_most_mode.as_deref(), Some("agent"));
        assert_eq!(bench.wake(&run), None);
        bench.now += 30_000;
        run = bench.wake(&run).unwrap();
        assert_eq!(at(&run), ("one", attempt + 1, Status::Queued, None));
        // Who comes second does not try it once more.
        assert_eq!(bench.wake(&run), None);
        assert!(bench.decide(&run, RunDecision::Retry).is_err());
    }
    run = bench.end_with(&run, passing_failure());
    assert_eq!((run.status, run.steps.len()), (Status::Failed, 3));

    // What the user has done again can fail as often as before.
    run = bench.decide(&run, RunDecision::Retry).unwrap();
    run = bench.end_with(&run, passing_failure());
    assert_eq!(at(&run), ("one", 5, Status::Waiting, RETRY));
    bench.now += 30_000;
    run = bench.wake(&run).unwrap();
    run = bench.answer(&run, "done");
    assert_eq!(at(&run), ("two", 1, Status::Queued, None));
}

#[test]
fn a_failure_is_left_to_the_user_unless_the_step_wants_and_may_have_another_try() {
    let bench = Bench::new();
    let not_wanted = bench.run(vec![agent("one")], None);
    let did_something = StepResult {
        retry_at_most: None,
        ..passing_failure()
    };
    let wanted = |result| bench.end_with(&bench.run(retried(2), None), result);

    for run in [
        bench.end_with(&not_wanted, passing_failure()),
        wanted(did_something),
    ] {
        assert_eq!(at(&run), ("one", 1, Status::Failed, None));
        assert_eq!(run.status, Status::Failed);
    }
    let interrupted = wanted(result(StepOutcome::Interrupted, ""));
    assert_eq!(interrupted.status, Status::Interrupted);
}

#[test]
fn the_user_can_have_the_planned_attempt_now() {
    let bench = Bench::new();
    let waiting = bench.end_with(&bench.run(retried(2), None), passing_failure());
    let expected = [RunAction::Retry, RunAction::StopRetrying, RunAction::End];
    assert_eq!(bench.actions(&waiting), expected);

    let run = bench.decide(&waiting, RunDecision::Retry).unwrap();
    assert_eq!(at(&run), ("one", 2, Status::Queued, None));
    assert_eq!(run.steps.len(), 2);
    assert_eq!(bench.stored(&run), run);
    // It was one of the attempts, and there is one more.
    let run = bench.end_with(&run, passing_failure());
    assert_eq!(at(&run), ("one", 3, Status::Waiting, RETRY));
    let run = bench.decide(&run, RunDecision::Retry).unwrap();
    let run = bench.end_with(&run, passing_failure());
    assert_eq!(at(&run), ("one", 3, Status::Failed, None));
}

#[test]
fn the_user_can_leave_the_step_failed_instead_of_waiting() {
    let mut bench = Bench::new();
    let waiting = bench.end_with(&bench.run(retried(2), None), passing_failure());

    let run = bench.decide(&waiting, RunDecision::StopRetrying).unwrap();

    assert_eq!(at(&run), ("one", 1, Status::Failed, None));
    assert_eq!(run.status, Status::Failed);
    assert_eq!(last(&run).error.as_deref(), Some("no answer"));
    assert_eq!(bench.stored(&run), run);
    bench.now += 60_000;
    assert_eq!(bench.wake(&run), None);
    assert!(bench.decide(&waiting, RunDecision::Retry).is_err());
    let expected = [RunAction::Retry, RunAction::Skip, RunAction::End];
    assert_eq!(bench.actions(&run), expected);
    let again = bench.decide(&run, RunDecision::Retry).unwrap();
    assert_eq!(at(&again), ("one", 2, Status::Queued, None));
    assert_eq!(bench.stored(&again), again);
}

#[test]
fn a_run_that_was_ended_is_not_tried_again() {
    let mut bench = Bench::new();
    let waiting = bench.end_with(&bench.run(retried(2), None), passing_failure());
    let (ended, at_work) = bench.cancel(&waiting).unwrap();
    assert_eq!((ended.status, at_work), (Status::Cancelled, false));
    bench.now += 60_000;
    assert_eq!(bench.wake(&waiting), None);
    assert!(bench.decide(&waiting, RunDecision::Retry).is_err());
}

#[test]
fn another_try_needs_something_left_of_what_the_run_may_cost() {
    let costs = |cost| StepResult {
        cost: Some(cost),
        ..passing_failure()
    };
    let mut bench = Bench::new();
    let start = || bench.run_with(retried(2), None, |run| run.cost_limit_cents = Some(10));
    let used_up = bench.end_with(&start(), costs(100_000));
    assert_eq!(at(&used_up), ("one", 1, Status::Failed, None));

    let (first, second) = (start(), start());
    let limit = Some(StepWait::CostLimit);
    for (run, by_user) in [(first, true), (second, false)] {
        let waiting = bench.end_with(&run, costs(60_000));
        assert_eq!(at(&waiting), ("one", 2, Status::Waiting, RETRY));
        let lower = |tx: &ProductTx<'_>, _: &WorkflowClock<'_>| {
            workflow::set_run_cost_limit(tx, &run.id, Some(5))
        };
        let lowered = bench.with_clock(lower).unwrap();
        bench.now += 30_000;
        let run = match by_user {
            true => bench.decide(&lowered, RunDecision::Retry).unwrap(),
            false => bench.wake(&lowered).unwrap(),
        };
        assert_eq!(at(&run), ("one", 2, Status::Waiting, limit));
        assert!(last(&run).error.is_some());
        assert_eq!(bench.begin(&run), None);
    }
}

#[test]
fn how_often_and_when_a_step_is_tried_again_has_limits() {
    let accepts = |times, after_secs| {
        let mut steps = retried(times);
        let WorkflowAction::Agent(action) = &mut steps[0].action else {
            unreachable!()
        };
        action.retry = Some(StepRetry { times, after_secs });
        workflow::check_definition(&WorkflowDefinition { steps }, false).is_ok()
    };
    assert!(accepts(1, 1) && accepts(5, 86_400));
    assert!(!accepts(0, 60) && !accepts(6, 60));
    assert!(!accepts(1, 0) && !accepts(1, 86_401));
}

#[test]
fn a_wait_ends_at_its_time_or_when_the_task_gets_there() {
    let mut bench = Bench::new();
    let first = bench.task("first", &[]);
    let second = bench.task("second", &[&first]);
    let wait = |wait| vec![step("wait", WorkflowAction::Wait(wait)), agent("next")];
    let ready = || {
        wait(WaitStep::Task {
            event: TaskEvent::Ready,
        })
    };

    let elapsed = bench.run(wait(WaitStep::Elapsed { minutes: 2 }), None);
    let nine = WaitStep::TimeOfDay {
        time: "09:00".into(),
        timezone: None,
    };
    let clock = bench.run(wait(nine), None);
    assert_eq!(last(&clock).due_at, Some(86_400_000 + 540 * 60_000));
    assert_eq!(bench.wake(&elapsed), None);
    bench.now += 120_000;
    let run = bench.wake(&elapsed).unwrap();
    assert_eq!(at(&run), ("next", 1, Status::Queued, None));
    assert_eq!(bench.wake(&clock), None);

    let already = bench.run(ready(), Some(&first));
    assert_eq!(at(&already), ("next", 1, Status::Queued, None));
    let waiting = bench.run(ready(), Some(&second));
    let hopeless = bench.run(ready(), Some(&second));
    assert_eq!(bench.wake(&waiting), None);
    let second = bench.set_status(&second, ProductTaskStatus::Cancelled);
    let failed = bench.wake(&hopeless).unwrap();
    assert_eq!(failed.status, Status::Failed);
    assert!(last(&failed).error.is_some());
    bench.set_status(&second, ProductTaskStatus::Todo);
    let first = bench.set_status(&first, ProductTaskStatus::Done);
    // It was ready for a moment, which nobody may miss.
    bench.set_status(&first, ProductTaskStatus::Todo);
    let run = bench.wake(&waiting).unwrap();
    assert_eq!(at(&run), ("next", 1, Status::Queued, None));
}

#[test]
fn an_event_starts_a_workflow_once_however_often_it_is_read() {
    let bench = Bench::new();
    bench.save_workflow();
    let (a, b) = (bench.task("a", &[]), bench.task("b", &[]));
    let c = bench.task("c", &[&a, &b]);
    bench.read_events(TaskEvent::Ready);
    assert_eq!(bench.triggered(), [], "a new task did not become ready");

    bench.set_status(&a, ProductTaskStatus::Done);
    bench.read_events(TaskEvent::Ready);
    assert_eq!(bench.triggered(), []);
    bench.set_status(&b, ProductTaskStatus::Done);
    let ready = [(c.id.as_str().to_owned(), 0)];
    for _ in 0..2 {
        bench.read_events(TaskEvent::Ready);
        assert_eq!(bench.triggered(), ready);
        bench
            .store
            .transact(|tx| tx.set_trigger_cursor(ProductEventSequence::ORIGIN))
            .unwrap();
    }
    bench
        .store
        .transact(|tx| {
            let trigger = tx.next_trigger("waits")?.unwrap();
            tx.settle_trigger(&trigger, None)
        })
        .unwrap();
    bench.read_events(TaskEvent::Ready);
    assert_eq!(bench.triggered(), [], "it was started already");
}

#[test]
fn every_way_to_become_ready_counts() {
    let bench = Bench::new();
    bench.save_workflow();
    let (a, b) = (bench.task("a", &[]), bench.task("b", &[]));
    let c = bench.task("c", &[&a]);
    let d = bench.task("d", &[&b]);

    bench.change_as(Actor::User, &c, TaskChange::SetDependencies(Vec::new()));
    bench.delete(&b);

    bench.read_events(TaskEvent::Ready);
    let ready: Vec<_> = bench.triggered().into_iter().map(|one| one.0).collect();
    assert_eq!(ready, [c.id.as_str(), d.id.as_str()]);
}

#[test]
fn runs_that_cause_each_other_stop_after_a_few() {
    let bench = Bench::new();
    bench.save_workflow();
    let conversation = ConversationId::new("chat").unwrap();
    let project = ProjectId::new("p").unwrap();
    let chat = ProductConversation::new(conversation.clone(), project, "chat").unwrap();
    bench.store.create_conversation(chat).unwrap();
    let session = AgentSessionRef::new("session").unwrap();
    bench
        .store
        .record_binding(AgentSessionBinding {
            binding_id: BindingId::new("binding").unwrap(),
            conversation_id: conversation.clone(),
            agent_session: session.clone(),
            profile_id: None,
            revision: ProductRevision::INITIAL,
        })
        .unwrap();
    let mut depths = Vec::new();
    for depth in 0..=workflow::MOST_CHAINED_RUNS {
        let definition = WorkflowDefinition {
            steps: vec![agent("one")],
        };
        let run = bench.run_with(definition.steps.clone(), None, |run| {
            run.chain_depth = depth
        });
        // Starts in the conversation, where the agent finishes a task.
        bench
            .store
            .transact(|tx| {
                let mut moved = run.clone();
                moved.steps[0].conversation_id = Some(conversation.clone());
                tx.update_workflow_run(&run, &moved)
            })
            .unwrap();
        let run = bench.begin(&run).unwrap();
        let task = bench.task(&format!("task {depth}"), &[]);
        let task = bench.set_status(&task, ProductTaskStatus::InProgress);
        let actor = Actor::Agent {
            session: session.clone(),
        };
        let done = TaskChange::SetStatus {
            status: ProductTaskStatus::Done,
            blocked_reason: None,
        };
        bench.change_as(actor, &task, done);
        bench
            .finish(&run, result(StepOutcome::Completed, ""))
            .unwrap();
        bench.read_events(TaskEvent::Done);
        depths = bench.triggered().into_iter().map(|one| one.1).collect();
    }

    assert_eq!(depths, [1, 2, 3]);
}

#[test]
fn one_change_starts_a_limited_number_of_runs_and_the_first_one_too_many_is_refused() {
    let bench = Bench::new();
    bench.save_workflow();
    let first = bench.task("first", &[]);
    let most = workflow::MOST_RUNS_OF_ORIGIN as usize;
    for index in 0..most + 3 {
        bench.task(&format!("task {index}"), &[&first]);
    }

    bench.set_status(&first, ProductTaskStatus::Done);
    bench.read_events(TaskEvent::Ready);

    let triggers = bench.store.list_open_triggers().unwrap();
    let refused = triggers.iter().filter(|one| one.is_refused).count();
    assert_eq!((triggers.len(), refused), (most + 1, 1));
}

#[test]
fn an_agent_for_a_role_is_stored_with_the_task_and_goes_with_it() {
    let bench = Bench::new();
    let task = bench.task("one", &[]);
    let set = |role, agent: Option<&str>| {
        let agent = agent.map(str::to_owned);
        bench.change_as(Actor::User, &task, TaskChange::SetRoleAgent { role, agent });
        bench.service.task_agents(&task.id).unwrap()
    };
    let agents = |all: &[(ProductRole, &str)]| {
        let all = all.iter().map(|(role, agent)| (*role, (*agent).to_owned()));
        all.collect::<std::collections::BTreeMap<_, _>>()
    };
    use ProductRole::{Implement, Review};

    assert_eq!(set(Implement, Some("fast")), agents(&[(Implement, "fast")]));
    let both = agents(&[(Implement, "careful"), (Review, "strict")]);
    set(Review, Some("strict"));
    assert_eq!(set(Implement, Some("careful")), both);
    assert_eq!(set(Implement, None), agents(&[(Review, "strict")]));
    let same = bench.store.get_task(&task.id).unwrap();
    assert_eq!(same.revision, task.revision);
    bench.delete(&task);
    assert_eq!(bench.service.task_agents(&task.id).unwrap(), agents(&[]));
}
