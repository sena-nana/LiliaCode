#![cfg(unix)]

//! Runs with several steps, their agents and what ends or interrupts them.

mod support;

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lilia_contracts::{
    Actor, AgentStep, ConditionOutcome, ConditionStep, ConfirmStep, ConversationId, IdempotencyKey,
    LocalDate, ProductCommandMeta, ProductRole, ProductTask, ProductTaskStatus, ProductWorkflowRun,
    ProductWorkflowRunStatus as Status, ProjectId, StepCondition, StepRetry, StepWait, TaskEvent,
    WorkflowAction, WorkflowRunId, WorkflowStep,
};
use lilia_harness::{
    AgentProblem, AutomationRunStatus, ConversationRunState, HarnessError, LiliaHarnessOptions,
    LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode, LiliaProfileSpec, SaveAutomationInput,
    SubagentApprovalQueue,
};
use lilia_product::workflow::{self, RunAction, RunDecision, WorkflowClock};
use lilia_product::{AttentionReason, AttentionSubject, NewTask, ProductCommand, TaskChange};
use mutsuki_agent_contracts::{
    AgentRole, AgentRunStatus, AgentUsage, ModelGenerateRequest, PermissionDecisionKind,
    ProtocolError, ProtocolErrorClass, SubAgentRunStatus,
};
use serde_json::json;
use support::{Reply, ScriptedAdapter, reply, text, tool_call};

const HOME: &str = "LILIA_TEST_WORKFLOW_HOME";
const DIES_AFTER: &str = "LILIA_TEST_WORKFLOW_DIES_AFTER";
const FLOW: &str = "flow";
const FINE: &str = "looked at it\n结论：没有发现问题";
const PROBLEMS: &str = "one is missing\n结论：发现问题";

fn open(
    home: &Path,
    script: impl FnMut(&ModelGenerateRequest) -> Reply + Send + 'static,
) -> LiliaHarnessRuntime {
    open_with_model(home, "claude-sonnet-4", script)
}

fn open_with_model(
    home: &Path,
    model: &str,
    script: impl FnMut(&ModelGenerateRequest) -> Reply + Send + 'static,
) -> LiliaHarnessRuntime {
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let main = ScriptedAdapter::with_script(script);
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace),
            providers: vec![main.config("scripted", model)],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .unwrap()
}

/// What the user or the workflow said last.
fn prompt(request: &ModelGenerateRequest) -> String {
    let mut messages = request.request.messages.iter().rev();
    let last = messages.find(|message| message.role == AgentRole::User);
    last.unwrap().content.clone()
}

fn agent(id: &str, permission_mode: Option<LiliaPermissionMode>) -> WorkflowStep {
    step(
        id,
        WorkflowAction::Agent(AgentStep {
            prompt: format!("do {id}"),
            permission_mode: permission_mode.map(|mode| mode.as_str().into()),
            ..AgentStep::default()
        }),
    )
}

fn step(id: &str, action: WorkflowAction) -> WorkflowStep {
    WorkflowStep {
        id: id.into(),
        name: id.into(),
        action,
    }
}

fn flow(steps: Vec<WorkflowStep>) -> SaveAutomationInput {
    SaveAutomationInput {
        id: Some(FLOW.into()),
        name: "Flow".into(),
        steps,
        interval_secs: 86_400,
        enabled: true,
        ..Default::default()
    }
}

/// Make, check, back to make once, confirm, sum up.
fn checked() -> Vec<WorkflowStep> {
    vec![
        agent("make", None),
        agent("check", Some(LiliaPermissionMode::ReadOnly)),
        step(
            "checked",
            WorkflowAction::Condition(ConditionStep {
                when: StepCondition::Result {
                    step: "check".into(),
                    problems: true,
                },
                then: ConditionOutcome::GoBack {
                    step: "make".into(),
                    times: 1,
                },
            }),
        ),
        step(
            "confirm",
            WorkflowAction::Confirm(ConfirmStep {
                question: "ok?".into(),
                send_back_to: Some("make".into()),
            }),
        ),
        agent("sum", None),
    ]
}

fn runs(runtime: &LiliaHarnessRuntime) -> Vec<ProductWorkflowRun> {
    runtime.product_store().list_workflow_runs(None).unwrap()
}

fn only_run(runtime: &LiliaHarnessRuntime) -> ProductWorkflowRun {
    let mut runs = runs(runtime);
    assert_eq!(runs.len(), 1, "{runs:?}");
    runs.remove(0)
}

fn attempts(run: &ProductWorkflowRun) -> Vec<(&str, Status)> {
    run.steps
        .iter()
        .map(|step| (step.step_id.as_str(), step.status))
        .collect()
}

fn conversation_of(run: &ProductWorkflowRun) -> Option<ConversationId> {
    run.steps.last().unwrap().conversation_id.clone()
}

fn conversation(run: &ProductWorkflowRun) -> ConversationId {
    conversation_of(run).unwrap()
}

fn decide(
    runtime: &LiliaHarnessRuntime,
    run: &ProductWorkflowRun,
    decision: RunDecision,
) -> ProductWorkflowRun {
    let executor = runtime.turn_executor();
    let last = run.steps.last().unwrap();
    executor
        .decide_run(&run.id, &last.step_id, last.attempt, &decision)
        .unwrap();
    executor.execute_run(&run.id).unwrap().unwrap()
}

/// Waits for what another thread does.
fn eventually<T>(mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(Instant::now() < deadline, "it never happened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn answer(runtime: &LiliaHarnessRuntime, id: &ConversationId, kind: PermissionDecisionKind) {
    let pending = runtime
        .conversation_pending_approvals(id)
        .unwrap()
        .remove(0);
    let turn = pending.request.turn_id.clone();
    runtime
        .submit_conversation_approval(id, &turn, vec![pending.decision(kind)])
        .unwrap();
}

fn model_error() -> Reply {
    Err(ProtocolError {
        code: "agent.adapter.http_status".into(),
        class: ProtocolErrorClass::NonRetryable,
        message: "refused".into(),
        retry_after_ms: None,
    })
}

fn touch() -> Reply {
    tool_call(
        "touch",
        "terminal.exec",
        json!({ "program": "touch", "args": ["made.txt"] }),
    )
}

fn project(runtime: &LiliaHarnessRuntime) -> ProjectId {
    let store = runtime.product_store();
    store.ensure_default_workspace_project(None).unwrap().id
}

fn execute(runtime: &LiliaHarnessRuntime, command: ProductCommand, on: Option<&ProductTask>) {
    let id = uuid::Uuid::new_v4().to_string();
    let key = IdempotencyKey::new(id.clone()).unwrap();
    let mut meta = ProductCommandMeta::create(id, key).unwrap();
    meta.actor = Some(Actor::User);
    meta.expected_revision = on.map(|task| task.revision.into());
    runtime.product_service().execute(&meta, &command).unwrap();
}

fn task(runtime: &LiliaHarnessRuntime, title: &str) -> ProductTask {
    let new = NewTask::new(project(runtime), title);
    execute(runtime, ProductCommand::CreateTask(new), None);
    let tasks = runtime.product_store().list_tasks().unwrap();
    tasks.into_iter().find(|task| task.title == title).unwrap()
}

fn change(runtime: &LiliaHarnessRuntime, task: &ProductTask, change: TaskChange) {
    let id = task.id.clone();
    execute(
        runtime,
        ProductCommand::ChangeTask { id, change },
        Some(task),
    );
}

fn needs_user(runtime: &LiliaHarnessRuntime) -> Vec<(AttentionSubject, AttentionReason)> {
    let today = LocalDate::new(2026, 12, 25).unwrap();
    let overview = runtime
        .project_overview(&project(runtime), today, Vec::new())
        .unwrap();
    overview
        .attention
        .into_iter()
        .map(|item| (item.subject, item.reason))
        .collect()
}

/// Writes down each request, and finds problems in the first check only.
fn working_agent(home: &Path) -> impl FnMut(&ModelGenerateRequest) -> Reply + Send + 'static {
    let requests = home.join("requests");
    move |request| {
        let prompt = prompt(request);
        let step = prompt.lines().next().unwrap().to_owned();
        let mut done = std::fs::read_to_string(&requests).unwrap_or_default();
        done.push_str(&step);
        done.push('\n');
        std::fs::write(&requests, done).unwrap();
        match step.as_str() {
            "do check" if !has_answered(request, PROBLEMS) => text(PROBLEMS),
            "do check" => text(FINE),
            _ => text("made it"),
        }
    }
}

fn has_answered(request: &ModelGenerateRequest, answer: &str) -> bool {
    let mut messages = request.request.messages.iter();
    messages.any(|message| message.role == AgentRole::Assistant && message.content == answer)
}

/// Does what the user would until the run is over: sends the first result back, then approves, and
/// tries again what was interrupted.
fn use_it(runtime: &LiliaHarnessRuntime) -> ProductWorkflowRun {
    if runs(runtime).is_empty() {
        runtime.run_automation_now(FLOW).unwrap();
    }
    loop {
        support::run_due(runtime);
        let run = only_run(runtime);
        let sent_back = run
            .steps
            .iter()
            .any(|step| step.step_id == "confirm" && step.goes_to.is_some());
        let decision = match run.status {
            Status::Completed => return run,
            Status::Interrupted => RunDecision::Retry,
            Status::Waiting if sent_back => RunDecision::Approve,
            Status::Waiting => RunDecision::SendBack("add a test".into()),
            status => panic!("the run is {status:?}: {run:?}"),
        };
        decide(runtime, &run, decision);
    }
}

#[test]
#[ignore = "the process that the test below kills"]
fn use_a_workflow() {
    let Some(home) = std::env::var_os(HOME) else {
        return;
    };
    let home = Path::new(&home).to_owned();
    let dies_after: usize = std::env::var(DIES_AFTER).unwrap().parse().unwrap();
    let runtime = open(&home, working_agent(&home));
    runtime.save_automation(flow(checked())).unwrap();
    die_after_writes(&runtime, dies_after);
    use_it(&runtime);
}

fn die_after_writes(runtime: &LiliaHarnessRuntime, dies_after: usize) {
    let writes = AtomicUsize::new(0);
    runtime
        .automation_service()
        .set_listener(Some(Arc::new(move || {
            if writes.fetch_add(1, Ordering::SeqCst) + 1 == dies_after {
                std::process::abort();
            }
        })));
}

/// Runs an ignored test in a process that dies after so many writes. Returns whether it ended first.
fn run_killed(test: &str, home: &Path, dies_after: usize) -> bool {
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env(HOME, home)
        .env(DIES_AFTER, dies_after.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    if !ended.success() {
        assert_eq!(ended.code(), None, "the process failed by itself");
    }
    ended.success()
}

#[test]
fn a_run_killed_after_any_write_goes_on_without_doing_a_step_twice() {
    for dies_after in 1.. {
        let home = tempfile::tempdir().unwrap();
        if run_killed("use_a_workflow", home.path(), dies_after) {
            // Seven turns begin and end, and the user decides twice.
            assert!(dies_after > 16, "it wrote only {dies_after} times");
            return;
        }

        let runtime = open(home.path(), working_agent(home.path()));
        let interrupted = |run: &ProductWorkflowRun| {
            let steps = run.steps.iter();
            steps
                .filter(|step| step.status == Status::Interrupted)
                .count()
        };
        let found = runs(&runtime).iter().map(&interrupted).sum::<usize>();
        let run = use_it(&runtime);

        assert_eq!(interrupted(&run), found, "after {dies_after} writes");
        assert!(found <= 1);
        assert!(!runtime.mark_run_seen(&run.id).unwrap());
        let completed: Vec<_> = run
            .steps
            .iter()
            .filter(|step| step.status == Status::Completed)
            .map(|step| step.step_id.as_str())
            .collect();
        let expected =
            "make check checked make check checked confirm make check checked confirm sum";
        assert_eq!(completed.join(" "), expected, "after {dies_after} writes");
        let requests = std::fs::read_to_string(home.path().join("requests")).unwrap();
        let requests = requests.lines().count();
        assert!((7..=7 + found).contains(&requests), "{requests} requests");
    }
}

#[test]
fn an_answered_approval_lets_the_run_go_on_to_its_end() {
    let home = tempfile::tempdir().unwrap();
    let mut asked = 0;
    let runtime = open(home.path(), move |_| {
        asked += 1;
        if asked % 2 == 1 {
            touch()
        } else {
            text("made it")
        }
    });
    let mut one_step = flow(Vec::new());
    one_step.prompt = "go".into();
    one_step.permission_mode = Some(LiliaPermissionMode::Ask);
    runtime.save_automation(one_step).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let run = only_run(&runtime);
    assert_eq!(run.steps[0].waits_for, Some(StepWait::Answer));
    assert!(runtime.run_automation_now(FLOW).is_err());

    answer(
        &runtime,
        &conversation(&run),
        PermissionDecisionKind::Approved,
    );

    let done = eventually(|| Some(only_run(&runtime)).filter(|run| run.status != Status::Waiting));
    assert_eq!(attempts(&done), [("agent", Status::Completed)]);
    assert_eq!(done.steps[0].summary, "made it");

    runtime.delete_automation(FLOW).unwrap();
    let ask = Some(LiliaPermissionMode::Ask);
    let steps = vec![agent("one", ask), agent("two", ask)];
    runtime.save_automation(flow(steps)).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let (report, reports) = std::sync::mpsc::channel();
    let report = Mutex::new(report);
    let service = runtime.automation_service();
    service.set_reporter(Some(Arc::new(move |run| {
        let _ = report.lock().unwrap().send(run.status);
    })));
    for asks in ["one", "two"] {
        let run = eventually(|| {
            let run = only_run(&runtime);
            let last = run.steps.last().unwrap();
            let waits = last.waits_for == Some(StepWait::Answer) && last.step_id == asks;
            waits.then_some(run)
        });
        let chat = conversation(&run);
        let subject = AttentionSubject::Conversation(chat.clone());
        let asked = needs_user(&runtime);
        assert!(
            asked.iter().any(|(about, _)| *about == subject),
            "{asked:?}"
        );
        answer(&runtime, &chat, PermissionDecisionKind::Approved);
    }
    eventually(|| (only_run(&runtime).status == Status::Completed).then_some(()));
    service.set_reporter(None);
    assert_eq!(reports.iter().collect::<Vec<_>>(), [Status::Waiting]);
}

#[test]
fn a_limit_reached_after_an_answer_makes_the_run_wait() {
    for restarts in [false, true] {
        let home = tempfile::tempdir().unwrap();
        // Each request costs $3.
        let asks = |calls| reply("", calls, AgentUsage::new(1_000_000, 0));
        let look_again = move |_: &ModelGenerateRequest| asks(look().unwrap().tool_calls);
        let mut asked = false;
        let mut runtime = open(home.path(), move |request| {
            match std::mem::replace(&mut asked, true) {
                false => asks(touch().unwrap().tool_calls),
                true => look_again(request),
            }
        });
        let mut input = flow(vec![agent("one", Some(LiliaPermissionMode::Ask))]);
        input.cost_limit_cents = Some(500);
        runtime.save_automation(input).unwrap();
        runtime.run_automation_now(FLOW).unwrap();
        if restarts {
            drop(runtime);
            runtime = open(home.path(), look_again);
        }
        let run = only_run(&runtime);
        assert_eq!(run.steps[0].waits_for, Some(StepWait::Answer));

        let chat = conversation(&run);
        let asked = runtime.conversation_pending_approvals(&chat).unwrap();
        let decision = asked[0].decision(PermissionDecisionKind::Approved);
        let turn = asked[0].request.turn_id.clone();
        let refused = runtime.submit_conversation_approval(&chat, &turn, vec![decision]);
        assert!(refused.is_err());

        let run = eventually(|| {
            let run = only_run(&runtime);
            (run.steps[0].waits_for != Some(StepWait::Answer)).then_some(run)
        });
        assert_eq!(run.steps[0].waits_for, Some(StepWait::CostLimit), "{run:?}");
        let error = run.steps[0].error.as_deref().unwrap();
        assert!(error.contains("$5.00"), "{error}");
        assert_eq!(run.steps[0].cost, Some(6_000_000));
    }
}

#[test]
#[ignore = "the process that a_killed_attempt_costs_what_it_used kills"]
fn use_an_expensive_agent() {
    let home = std::path::PathBuf::from(std::env::var(HOME).unwrap());
    let mut asked = 0;
    let runtime = open(&home, move |_| {
        asked += 1;
        if asked == 3 {
            std::process::abort();
        }
        let calls = look().unwrap().tool_calls;
        reply("", calls, AgentUsage::new(1_000_000, 0))
    });
    let mut input = flow(vec![agent("one", None)]);
    input.cost_limit_cents = Some(700);
    runtime.save_automation(input).unwrap();
    let _ = runtime.run_automation_now(FLOW);
}

#[test]
fn a_killed_attempt_costs_what_it_used() {
    let home = tempfile::tempdir().unwrap();
    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "use_an_expensive_agent", "--ignored"])
        .env(HOME, home.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(ended.code(), None, "the process failed by itself");

    let runtime = open(home.path(), |_| {
        let calls = look().unwrap().tool_calls;
        reply("", calls, AgentUsage::new(1_000_000, 0))
    });

    let run = only_run(&runtime);
    assert_eq!(run.status, Status::Interrupted);
    let spent = || runtime.run_view(&run.id).unwrap().unwrap().spent_usd;
    assert_eq!(spent(), 6.0);
    let run = decide(&runtime, &run, RunDecision::Retry);
    assert_eq!(
        run.steps.last().unwrap().waits_for,
        Some(StepWait::CostLimit)
    );
    assert_eq!(spent(), 9.0);
}

#[test]
fn a_run_goes_on_after_its_project_was_deleted() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| text("done"));
    let own = runtime.create_project("own", None).unwrap().id;
    let confirm = ConfirmStep {
        question: "ok?".into(),
        send_back_to: None,
    };
    let mut input = flow(vec![
        agent("one", None),
        step("confirm", WorkflowAction::Confirm(confirm)),
        agent("two", None),
    ]);
    input.project_id = Some(own.as_str().into());
    runtime.save_automation(input).unwrap();
    runtime.run_automation_now(FLOW).unwrap();

    runtime.delete_project(&own).unwrap();

    let run = only_run(&runtime);
    let default = project(&runtime);
    assert_eq!(run.project_id.as_ref(), Some(&default));
    let automation = runtime.get_automation(FLOW).unwrap().unwrap();
    assert_eq!(automation.project_id.as_deref(), Some(default.as_str()));
    let subject = AttentionSubject::Run(run.id.clone());
    assert_eq!(needs_user(&runtime)[0].0, subject);
    let run = decide(&runtime, &run, RunDecision::Approve);
    assert_eq!(run.status, Status::Completed, "{run:?}");
    let chat = conversation(&run);
    let chat = runtime.product_store().get_conversation(&chat).unwrap();
    assert_eq!(chat.project_id, default);
}

#[test]
fn an_automation_that_cannot_start_says_so_and_is_planned_again() {
    let home = tempfile::tempdir().unwrap();
    let options = LiliaHarnessOptions::default();
    let runtime = LiliaHarnessRuntime::open_with_options(
        support::writer(home.path()),
        LiliaMode::Standard,
        options,
    )
    .unwrap();
    let mut input = flow(Vec::new());
    input.prompt = "go".into();
    runtime.save_automation(input).unwrap();
    let is_shown = |run: &ProductWorkflowRun| {
        let subject = AttentionSubject::Run(run.id.clone());
        let mut shown = needs_user(&runtime).into_iter();
        shown.any(|(about, reason)| {
            about == subject && matches!(reason, AttentionReason::Failed(Some(_)))
        })
    };

    support::run_due(&runtime);
    support::run_due(&runtime);

    let run = only_run(&runtime);
    assert_eq!((run.status, conversation_of(&run)), (Status::Failed, None));
    assert!(is_shown(&run));
    let automation = runtime.get_automation(FLOW).unwrap().unwrap();
    assert!(automation.enabled && automation.next_run_at_ms > Some(run.steps[0].started_at as u64));

    // Its settings are damaged.
    let paths = lilia_storage::LiliaDataPaths::from_home(home.path());
    let db = rusqlite::Connection::open(paths.product_db()).unwrap();
    db.execute_batch(
        "UPDATE product_entities
         SET payload_json = json_set(payload_json, '$.value.definitionRef', '{damaged')
         WHERE kind = 'workflow';",
    )
    .unwrap();
    support::run_due(&runtime);
    support::run_due(&runtime);

    let all = runs(&runtime);
    assert_eq!(all.len(), 2);
    assert!(is_shown(&all[0]));
    assert!(!runtime.get_automation(FLOW).unwrap().unwrap().enabled);
    let stored: String = db
        .query_row(
            "SELECT json_extract(payload_json, '$.value.definitionRef')
             FROM product_entities WHERE kind = 'workflow'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, "{damaged");
}

#[test]
fn an_automation_moved_during_its_run_goes_on_in_its_new_project() {
    let home = tempfile::tempdir().unwrap();
    let (asked, wait_asked) = std::sync::mpsc::channel();
    let (go_on, wait) = std::sync::mpsc::channel();
    let runtime = open(home.path(), move |_| {
        asked.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(60)).unwrap();
        text("done")
    });
    let [old, new] = ["old", "new"].map(|name| runtime.create_project(name, None).unwrap().id);
    let input = |project: &ProjectId, conversation_id| SaveAutomationInput {
        prompt: "go".into(),
        project_id: Some(project.as_str().into()),
        conversation_id,
        ..flow(Vec::new())
    };
    runtime.save_automation(input(&old, None)).unwrap();
    let executor = runtime.turn_executor();
    let running = std::thread::spawn(move || executor.run_automation_now(FLOW).unwrap());
    wait_asked.recv_timeout(Duration::from_secs(60)).unwrap();
    let first = conversation(&only_run(&runtime));

    let kept = Some(first.as_str().to_owned());
    runtime.save_automation(input(&new, kept)).unwrap();
    go_on.send(()).unwrap();
    running.join().unwrap();
    go_on.send(()).unwrap();
    runtime.run_automation_now(FLOW).unwrap();

    let second = conversation(&runs(&runtime)[0]);
    let store = runtime.product_store();
    let project_of = |id| store.get_conversation(id).unwrap().project_id;
    assert_eq!(
        [project_of(&first), project_of(&second)],
        [old, new.clone()]
    );

    let mut of_none = input(&new, Some(second.as_str().to_owned()));
    of_none.project_id = None;
    runtime.save_automation(of_none).unwrap();
    go_on.send(()).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    assert_ne!(project_of(&conversation(&runs(&runtime)[0])), new);
}

#[test]
fn a_changed_schedule_counts_from_the_change_and_a_missed_run_is_made_up_for() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| text("done"));
    let input = |interval_secs| SaveAutomationInput {
        prompt: "go".into(),
        interval_secs,
        ..flow(Vec::new())
    };
    let next = || {
        let automation = runtime.get_automation(FLOW).unwrap().unwrap();
        automation.next_run_at_ms.unwrap()
    };
    let paths = lilia_storage::LiliaDataPaths::from_home(home.path());
    let db = rusqlite::Connection::open(paths.product_db()).unwrap();
    let ran_long_ago = || {
        db.execute_batch(
            "UPDATE product_entities SET payload_json = json_set(
               payload_json, '$.value.definitionRef',
               json_set(json_extract(payload_json, '$.value.definitionRef'),
                        '$.last_run_at_ms', 1000, '$.next_run_at_ms', 2000) || '')
             WHERE kind = 'workflow';",
        )
        .unwrap();
    };
    runtime.save_automation(input(3_600)).unwrap();
    ran_long_ago();
    let now = now_ms();

    runtime.save_automation(input(3_600)).unwrap();
    assert!(next() < now, "it is still due");
    runtime.save_automation(input(7_200)).unwrap();
    assert!(next() >= now + 7_200_000);
    let planned = next();
    runtime
        .save_automation(SaveAutomationInput {
            prompt: "go on".into(),
            ..input(7_200)
        })
        .unwrap();
    runtime.toggle_automation(FLOW, true).unwrap();
    assert_eq!(next(), planned, "what it does is no matter of when");

    ran_long_ago();
    runtime.toggle_automation(FLOW, false).unwrap();
    runtime.toggle_automation(FLOW, true).unwrap();
    assert!(next() >= now + 7_200_000);
}

#[test]
fn an_automation_that_runs_once_does_so_at_its_time_whatever_ran_before() {
    let home = tempfile::tempdir().unwrap();
    let (asked, was_asked) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel();
    let runtime = open(home.path(), move |_| {
        asked.send(()).unwrap();
        may_go_on.recv().unwrap();
        text("done")
    });
    let input = |once_at_ms| SaveAutomationInput {
        prompt: "go".into(),
        once_at_ms,
        ..flow(Vec::new())
    };
    let plan = || {
        let automation = runtime.get_automation(FLOW).unwrap().unwrap();
        (automation.enabled, automation.next_run_at_ms)
    };
    runtime.save_automation(input(None)).unwrap();
    let at = now_ms() + 2_000;
    std::thread::scope(|scope| {
        let run = scope.spawn(|| runtime.run_automation_now(FLOW).unwrap());
        was_asked.recv().unwrap();
        runtime.save_automation(input(Some(at))).unwrap();
        go_on.send(()).unwrap();
        run.join().unwrap();
    });
    assert_eq!(plan(), (true, Some(at)), "changed during a run");
    go_on.send(()).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    assert_eq!(plan(), (true, Some(at)), "run before its time");

    while now_ms() < at {
        assert_eq!(support::run_due(&runtime), []);
        std::thread::sleep(Duration::from_millis(50));
    }
    go_on.send(()).unwrap();
    assert_eq!(support::run_due(&runtime).len(), 1);
    assert_eq!(plan(), (false, None));
    assert_eq!(support::run_due(&runtime), []);
}

fn now_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_millis() as u64
}

#[test]
fn deleting_an_automation_ends_its_run() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| touch());
    let steps = vec![agent("one", Some(LiliaPermissionMode::Ask))];
    runtime.save_automation(flow(steps)).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let chat = conversation(&only_run(&runtime));

    assert!(runtime.delete_automation(FLOW).unwrap());

    let pending = runtime.conversation_pending_approvals(&chat).unwrap();
    assert!(pending.is_empty());
    let state = runtime.run_states().state(&chat);
    assert_eq!(state, ConversationRunState::Idle);
    assert!(runs(&runtime).is_empty());
}

#[test]
#[ignore = "the process that the test below kills"]
fn delete_a_waiting_automation() {
    let Some(home) = std::env::var_os(HOME) else {
        return;
    };
    let dies_after: usize = std::env::var(DIES_AFTER).unwrap().parse().unwrap();
    let runtime = open(Path::new(&home), |_| touch());
    let steps = vec![agent("one", Some(LiliaPermissionMode::Ask))];
    runtime.save_automation(flow(steps)).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    die_after_writes(&runtime, dies_after);
    runtime.delete_automation(FLOW).unwrap();
}

#[test]
fn a_request_cannot_be_answered_if_the_program_ends_while_its_automation_is_deleted() {
    for dies_after in 1.. {
        let home = tempfile::tempdir().unwrap();
        if run_killed("delete_a_waiting_automation", home.path(), dies_after) {
            assert!(dies_after > 1, "it wrote nothing");
            return;
        }
        let runtime = open(home.path(), |_| text("done"));
        let chats = runtime.product_store().list_conversations().unwrap();
        for chat in chats {
            let pending = runtime.conversation_pending_approvals(&chat.id).unwrap();
            assert!(pending.is_empty(), "after {dies_after} writes");
        }
    }
}

#[test]
fn what_a_model_without_a_price_used_is_said_to_be_missing() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open_with_model(home.path(), "own-model", |_| {
        reply("done", Vec::new(), AgentUsage::new(1_000, 10))
    });
    let steps = vec![agent("one", None), agent("two", None)];
    runtime.save_automation(flow(steps)).unwrap();
    runtime.run_automation_now(FLOW).unwrap();

    let run = only_run(&runtime).id;
    let view = runtime.run_view(&run).unwrap().unwrap();

    assert_eq!((view.spent_usd, view.has_unpriced), (0.0, true));
}

#[test]
fn an_answer_given_after_a_restart_lets_the_run_go_on() {
    let home = tempfile::tempdir().unwrap();
    let script = || {
        let mut asked = 0;
        move |_: &ModelGenerateRequest| {
            asked += 1;
            if asked == 1 { touch() } else { text("made it") }
        }
    };
    let runtime = open(home.path(), script());
    let steps = vec![
        agent("one", Some(LiliaPermissionMode::Ask)),
        agent("two", None),
    ];
    runtime.save_automation(flow(steps)).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    drop(runtime);

    let runtime = open(home.path(), |_| text("made it"));
    let run = only_run(&runtime);
    assert_eq!(run.steps[0].waits_for, Some(StepWait::Answer));
    answer(
        &runtime,
        &conversation(&run),
        PermissionDecisionKind::Approved,
    );

    eventually(|| (only_run(&runtime).status == Status::Completed).then_some(()));
    let run = only_run(&runtime);
    let expected = [("one", Status::Completed), ("two", Status::Completed)];
    assert_eq!(attempts(&run), expected);
}

#[test]
fn an_answer_given_before_it_was_written_that_the_run_waits_lets_it_go_on() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), {
        let mut asked = false;
        move |request| {
            if prompt(request) == "do make" && !std::mem::replace(&mut asked, true) {
                return touch();
            }
            text("done")
        }
    });
    let steps = vec![agent("make", None), agent("sum", None)];
    runtime.save_automation(flow(steps)).unwrap();
    let sql = |statements: &str| {
        let paths = lilia_storage::LiliaDataPaths::from_home(home.path());
        let db = rusqlite::Connection::open(paths.product_db()).unwrap();
        db.execute_batch(statements).unwrap();
    };
    sql(
        "CREATE TRIGGER full_disk BEFORE UPDATE OF status ON workflow_steps
         WHEN new.status = 'waiting' BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    );

    runtime.run_automation_now(FLOW).unwrap();
    let run = only_run(&runtime);
    assert_eq!(attempts(&run), [("make", Status::Running)]);
    let asked = conversation(&run);
    answer(&runtime, &asked, PermissionDecisionKind::Approved);
    let states = runtime.run_states();
    eventually(|| (states.state(&asked) == ConversationRunState::Idle).then_some(()));
    sql("DROP TRIGGER full_disk;");
    support::run_due(&runtime);

    let run = only_run(&runtime);
    assert_eq!(
        attempts(&run),
        [("make", Status::Completed), ("sum", Status::Completed)]
    );
    assert_eq!(run.status, Status::Completed);
}

#[test]
fn each_step_has_the_mode_it_was_given_when_the_run_started() {
    let home = tempfile::tempdir().unwrap();
    let (asked, was_asked) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel();
    let runtime = open(home.path(), move |_| {
        asked.send(()).unwrap();
        may_go_on.recv().unwrap();
        text("made it")
    });
    use LiliaPermissionMode::{Ask, AutoEdit, Bypass, ReadOnly};
    runtime.set_global_lilia_permission_mode(Ask).unwrap();
    let steps = vec![
        agent("bypass", Some(Bypass)),
        agent("read", Some(ReadOnly)),
        agent("default", None),
        step(
            "confirm",
            WorkflowAction::Confirm(ConfirmStep {
                question: "ok?".into(),
                send_back_to: None,
            }),
        ),
        agent("later", Some(AutoEdit)),
        agent("later default", None),
    ];
    runtime.save_automation(flow(steps)).unwrap();
    let modes_of_steps = |number: usize| {
        let modes = (0..number).map(|_| {
            was_asked.recv().unwrap();
            let chat = conversation(&only_run(&runtime));
            let bridge = runtime.conversation_bridge();
            let mode = bridge.effective_lilia_permission_mode_for_conversation(&chat);
            assert_eq!(
                runtime.conversation_lilia_permission_mode(&chat),
                runtime.global_lilia_permission_mode(),
                "it is not the mode of the conversation"
            );
            if mode == Bypass {
                let own = runtime.set_conversation_lilia_permission_mode(&chat, ReadOnly);
                own.unwrap();
            }
            let global = runtime.global_lilia_permission_mode();
            runtime.set_global_lilia_permission_mode(ReadOnly).unwrap();
            let lowered = bridge.effective_lilia_permission_mode_for_conversation(&chat);
            runtime.set_global_lilia_permission_mode(global).unwrap();
            let expected = if mode == AutoEdit { AutoEdit } else { ReadOnly };
            assert_eq!(lowered, expected, "{mode:?}");
            go_on.send(()).unwrap();
            mode
        });
        modes.collect::<Vec<_>>()
    };
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let run = scope.spawn(move || executor.run_automation_now(FLOW).unwrap());
        assert_eq!(modes_of_steps(3), [Bypass, ReadOnly, Ask]);
        run.join().unwrap();
    });
    runtime.set_global_lilia_permission_mode(Bypass).unwrap();

    std::thread::scope(|scope| {
        let run = scope.spawn(|| decide(&runtime, &only_run(&runtime), RunDecision::Approve));
        assert_eq!(modes_of_steps(2), [AutoEdit, Ask]);
        assert_eq!(run.join().unwrap().status, Status::Completed);
    });

    // The user goes on in the last one.
    let chat = conversation(&only_run(&runtime));
    runtime.pin_conversation_permission_mode(&chat).unwrap();
    runtime.set_global_lilia_permission_mode(Ask).unwrap();
    let mode = runtime.conversation_lilia_permission_mode(&chat);
    assert_eq!(mode, Bypass);
}

fn in_conversation(id: &str, conversation: &ConversationId) -> SaveAutomationInput {
    SaveAutomationInput {
        id: Some(id.into()),
        name: id.into(),
        prompt: id.into(),
        conversation_id: Some(conversation.as_str().to_owned()),
        interval_secs: 86_400,
        enabled: true,
        ..Default::default()
    }
}

fn create_conversation(runtime: &LiliaHarnessRuntime) -> ConversationId {
    let project = project(runtime);
    let created = runtime.create_conversation(Some(&project), "shared");
    created.unwrap().id
}

#[test]
fn a_shared_conversation_keeps_its_mode_and_its_run_the_one_it_started_with() {
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    let home = tempfile::tempdir().unwrap();
    // The first request uses up the limit.
    let mut asked = 0;
    let runtime = open(home.path(), move |request| {
        asked += 1;
        match asked {
            1 => reply(
                "",
                look().unwrap().tool_calls,
                AgentUsage::new(1_000_000, 0),
            ),
            _ if request.request.messages.last().unwrap().role == AgentRole::User => touch(),
            _ => text("made it"),
        }
    });
    let made = home.path().join("workspace/made.txt");
    runtime.set_global_lilia_permission_mode(Ask).unwrap();
    let chat = create_conversation(&runtime);
    let mut input = in_conversation(FLOW, &chat);
    input.cost_limit_cents = Some(100);
    runtime.save_automation(input).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let run = only_run(&runtime);
    assert_eq!(run.steps[0].waits_for, Some(StepWait::CostLimit));
    runtime
        .set_conversation_lilia_permission_mode(&chat, Bypass)
        .unwrap();
    let executor = runtime.turn_executor();
    executor.set_run_cost_limit(&run.id, Some(500)).unwrap();

    let run = decide(&runtime, &run, RunDecision::Retry);

    assert_eq!(run.permission_mode.as_deref(), Some(Ask.as_str()));
    assert_eq!(run.steps[1].waits_for, Some(StepWait::Answer));
    assert!(!made.exists());
    assert_eq!(runtime.conversation_lilia_permission_mode(&chat), Bypass);
    executor.cancel_run(&run.id).unwrap();

    runtime.set_global_lilia_permission_mode(ReadOnly).unwrap();
    runtime
        .set_conversation_lilia_permission_mode(&chat, Bypass)
        .unwrap();
    let ended = runtime.run_automation_now(FLOW).unwrap();
    assert_eq!(ended.status, Status::Completed, "{ended:?}");
    assert!(made.exists());
    let allowed = runs(&runtime).remove(0).permission_mode;
    assert_eq!(allowed.as_deref(), Some(Bypass.as_str()));
}

#[test]
fn the_mode_and_the_limit_of_a_run_are_for_its_own_turns_only() {
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    for (of_user, of_run) in [(Ask, Bypass), (Bypass, ReadOnly)] {
        let home = tempfile::tempdir().unwrap();
        let (asked, was_asked) = std::sync::mpsc::channel();
        let release = Arc::new(Mutex::new(()));
        let held = Arc::clone(&release);
        let runtime = open(home.path(), move |request| {
            let is_asked = request.request.messages.last().unwrap().role == AgentRole::User;
            if prompt(request) == "chat" && is_asked {
                return touch();
            }
            if prompt(request) == FLOW {
                asked.send(()).unwrap();
                drop(held.lock().unwrap());
                return reply("done", Vec::new(), AgentUsage::new(1_000_000, 0));
            }
            text("made it")
        });
        let chat = create_conversation(&runtime);
        let mode = || runtime.conversation_lilia_permission_mode(&chat);
        runtime
            .set_conversation_lilia_permission_mode(&chat, of_user)
            .unwrap();
        let mut input = in_conversation(FLOW, &chat);
        input.permission_mode = Some(of_run);
        input.cost_limit_cents = Some(100);
        runtime.save_automation(input).unwrap();
        let hold = release.lock().unwrap();
        std::thread::scope(|scope| {
            let executor = runtime.turn_executor();
            let run = scope.spawn(move || executor.run_automation_now(FLOW).unwrap());
            was_asked.recv().unwrap();
            assert_eq!(mode(), of_user);
            let user = scope.spawn(|| {
                runtime
                    .turn_executor()
                    .run_conversation_prompt(&chat, "chat")
            });
            std::thread::sleep(Duration::from_millis(100));
            drop(hold);
            assert_eq!(run.join().unwrap().status, Status::Completed);
            let own = user.join().unwrap().unwrap().status;
            let expected = match of_user {
                Ask => AgentRunStatus::WaitingApproval,
                _ => AgentRunStatus::Completed,
            };
            assert_eq!(own, expected);
        });
        let made = home.path().join("workspace/made.txt");
        assert_eq!(made.exists(), of_user == Bypass);
        assert_eq!(mode(), of_user);
    }
}

#[test]
fn a_message_refused_while_a_run_waits_changes_nothing_for_the_run() {
    use LiliaPermissionMode::{Ask, Bypass};
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), write_twice);
    let chat = create_conversation(&runtime);
    runtime
        .set_conversation_lilia_permission_mode(&chat, Bypass)
        .unwrap();
    let mut input = in_conversation(FLOW, &chat);
    input.permission_mode = Some(Ask);
    runtime.save_automation(input).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let waits = || only_run(&runtime).steps[0].waits_for;
    let written = home.path().join("workspace/written.txt");
    for _ in 0..2 {
        assert_eq!(waits(), Some(StepWait::Answer));
        assert!(!written.exists());
        let refused = runtime.run_conversation_prompt(&chat, "and more");
        assert!(matches!(refused, Err(HarnessError::AnswerFirst)));
        answer(&runtime, &chat, PermissionDecisionKind::Approved);
    }
    assert!(written.exists());
    eventually(|| (only_run(&runtime).status == Status::Completed).then_some(()));
    assert_eq!(runtime.conversation_lilia_permission_mode(&chat), Bypass);
}

/// Touches one file, then writes another one.
fn write_twice(request: &ModelGenerateRequest) -> Reply {
    let messages = request.request.messages.iter().rev();
    let of_turn = messages.take_while(|message| message.role != AgentRole::User);
    match of_turn.filter(|it| it.role == AgentRole::Assistant).count() {
        0 => touch(),
        1 => tool_call(
            "write",
            "workspace.write_file",
            json!({ "path": "written.txt", "content": "x" }),
        ),
        _ => text("done"),
    }
}

#[test]
fn what_the_user_lowered_while_a_step_works_holds_back_its_next_write() {
    use LiliaPermissionMode::{Ask, Bypass};
    let home = tempfile::tempdir().unwrap();
    let (asked, was_asked) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
    let runtime = open(home.path(), move |request| {
        asked.send(()).unwrap();
        may_go_on.recv().unwrap();
        write_twice(request)
    });
    runtime.set_global_lilia_permission_mode(Bypass).unwrap();
    let steps = vec![agent("one", Some(Bypass))];
    runtime.save_automation(flow(steps)).unwrap();
    let run = std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let run = scope.spawn(move || executor.run_automation_now(FLOW));
        was_asked.recv().unwrap();
        let chat = conversation(&only_run(&runtime));
        let lowered = runtime.set_conversation_lilia_permission_mode(&chat, Ask);
        lowered.unwrap();
        go_on.send(()).unwrap();
        run.join().unwrap().unwrap()
    });
    assert_eq!(run.status, Status::Waiting);
    let chat = conversation(&only_run(&runtime));
    let workspace = home.path().join("workspace");
    assert!(!workspace.join("made.txt").exists());
    drop(runtime);

    let runtime = open(home.path(), write_twice);
    answer(&runtime, &chat, PermissionDecisionKind::Approved);

    assert!(workspace.join("made.txt").exists());
    assert!(!workspace.join("written.txt").exists());
    let pending = runtime.conversation_pending_approvals(&chat).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(runtime.conversation_lilia_permission_mode(&chat), Ask);
}

#[test]
fn what_the_user_lowered_while_a_run_waits_stays_lowered() {
    use LiliaPermissionMode::{AutoEdit, ReadOnly};
    for restarts in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let mut runtime = open(home.path(), write_twice);
        let chat = create_conversation(&runtime);
        let set = runtime.set_conversation_lilia_permission_mode(&chat, AutoEdit);
        set.unwrap();
        let mut automation = in_conversation(FLOW, &chat);
        automation.permission_mode = Some(AutoEdit);
        runtime.save_automation(automation).unwrap();
        let run = runtime.run_automation_now(FLOW).unwrap();
        assert_eq!(run.status, Status::Waiting);

        let set = runtime.set_conversation_lilia_permission_mode(&chat, ReadOnly);
        set.unwrap();
        if restarts {
            drop(runtime);
            runtime = open(home.path(), write_twice);
        } else {
            // It is refused, because the turn of the run waits.
            runtime.run_conversation_prompt(&chat, "hello").unwrap_err();
        }
        answer(&runtime, &chat, PermissionDecisionKind::Approved);
        let written = home.path().join("workspace/written.txt");
        assert!(!written.exists(), "restarts: {restarts}");
    }
}

/// A subagent in the background starts to write once its run failed or waits at its limit, or, if a
/// turn of the user started it, once the user lowered the mode of the conversation.
fn use_a_subagent_in_the_background(end_of_run: Option<Status>, home: &Path) {
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    let [may_write, tried] = [(); 2].map(|()| Arc::new(AtomicBool::new(false)));
    let (looked, looks) = std::sync::mpsc::channel();
    let runtime = open(home, {
        let (may_write, tried) = (Arc::clone(&may_write), Arc::clone(&tried));
        let (mut spawned, mut reached_limit) = (false, false);
        move |request| {
            let is_child = is_of_subagent(request);
            match () {
                _ if is_child && tried.load(Ordering::SeqCst) => text("done"),
                _ if is_child && (reached_limit || may_write.load(Ordering::SeqCst)) => {
                    while !may_write.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    tried.store(true, Ordering::SeqCst);
                    touch()
                }
                _ if is_child => {
                    let _ = looked.send(());
                    std::thread::sleep(Duration::from_millis(100));
                    look()
                }
                _ if !std::mem::replace(&mut spawned, true) => spawn_in_background(),
                _ if end_of_run == Some(Status::Waiting) => {
                    // The subagent asks meanwhile, before the limit counts.
                    std::thread::sleep(Duration::from_millis(500));
                    reached_limit = true;
                    let calls = look().unwrap().tool_calls;
                    reply("", calls, AgentUsage::new(1_000_000, 0))
                }
                _ if end_of_run.is_some() => model_error(),
                _ => text("done"),
            }
        }
    });
    let chat = create_conversation(&runtime);
    let set = |mode| runtime.set_conversation_lilia_permission_mode(&chat, mode);
    set(Bypass).unwrap();
    if let Some(end) = end_of_run {
        let mut automation = in_conversation(FLOW, &chat);
        automation.permission_mode = Some(Ask);
        automation.cost_limit_cents = Some(100);
        runtime.save_automation(automation).unwrap();
        let run = runtime.run_automation_now(FLOW).unwrap();
        assert_eq!(run.status, end);
        may_write.store(true, Ordering::SeqCst);
    } else {
        std::thread::scope(|scope| {
            let executor = runtime.turn_executor();
            let chat = &chat;
            let turn = scope.spawn(move || executor.run_conversation_prompt(chat, "go"));
            looks.recv().unwrap();
            set(ReadOnly).unwrap();
            may_write.store(true, Ordering::SeqCst);
            turn.join().unwrap().unwrap();
        });
    }
    eventually(|| {
        let status = status_of_subagent(&runtime, &chat)?;
        let is_over = !matches!(
            status,
            SubAgentRunStatus::Queued | SubAgentRunStatus::Running
        );
        is_over.then_some(())
    });
    assert!(tried.load(Ordering::SeqCst), "{end_of_run:?}");
}

#[test]
fn a_subagent_never_does_more_than_its_run_allowed_or_the_user_allows_now() {
    for end_of_run in [Some(Status::Failed), Some(Status::Waiting), None] {
        let home = tempfile::tempdir().unwrap();
        use_a_subagent_in_the_background(end_of_run, home.path());
        let made = home.path().join("workspace/made.txt");
        assert!(!made.exists(), "{end_of_run:?}");
    }
}

fn is_of_subagent(request: &ModelGenerateRequest) -> bool {
    let messages = serde_json::to_string(&request.request.messages).unwrap();
    messages.contains("child subagent")
}

fn spawn_in_background() -> Reply {
    tool_call(
        "spawn",
        "subagent.spawn",
        json!({ "prompt": "work", "role": "implementer", "background": true }),
    )
}

fn look_a_while() -> Reply {
    std::thread::sleep(Duration::from_millis(50));
    look()
}

fn status_of_subagent(
    runtime: &LiliaHarnessRuntime,
    chat: &ConversationId,
) -> Option<SubAgentRunStatus> {
    let subagents = runtime.conversation_subagents(chat).unwrap();
    subagents.into_iter().next().map(|subagent| subagent.status)
}

/// A subagent is queued until its thread takes it up.
fn until_subagent_runs(runtime: &LiliaHarnessRuntime, chat: &ConversationId) {
    let runs = Some(SubAgentRunStatus::Running);
    eventually(|| (status_of_subagent(runtime, chat) == runs).then_some(()));
}

#[test]
fn a_run_changes_nothing_for_a_subagent_of_the_user() {
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    for (of_user, of_run) in [(Ask, Bypass), (Bypass, ReadOnly)] {
        let home = tempfile::tempdir().unwrap();
        let (run_works, is_done) = (Arc::new(AtomicBool::new(false)), AtomicBool::new(false));
        let mut has_written = false;
        let runtime = open(home.path(), move |request| {
            if is_of_subagent(request) {
                if !run_works.load(Ordering::SeqCst) {
                    return look_a_while();
                }
                if !std::mem::replace(&mut has_written, true) {
                    return touch();
                }
                is_done.store(true, Ordering::SeqCst);
                return text("done");
            }
            if prompt(request) == FLOW {
                run_works.store(true, Ordering::SeqCst);
                return match is_done.load(Ordering::SeqCst) {
                    true => text("done"),
                    false => look_a_while(),
                };
            }
            match request.request.messages.last().unwrap().role {
                AgentRole::User => spawn_in_background(),
                _ => model_error(),
            }
        });
        let queue = Arc::new(SubagentApprovalQueue::default());
        runtime.set_subagent_approval_broker(Some(queue.clone()));
        let chat = create_conversation(&runtime);
        let set = runtime.set_conversation_lilia_permission_mode(&chat, of_user);
        set.unwrap();
        runtime.run_conversation_prompt(&chat, "mine").unwrap_err();
        let mut automation = in_conversation(FLOW, &chat);
        automation.permission_mode = Some(of_run);
        runtime.save_automation(automation).unwrap();

        let made = home.path().join("workspace/made.txt");
        std::thread::scope(|scope| {
            let executor = runtime.turn_executor();
            let run = scope.spawn(move || executor.run_automation_now(FLOW).unwrap());
            if of_user == Ask {
                let asked = eventually(|| queue.pending().into_iter().next());
                assert!(!made.exists() && !run.is_finished());
                queue.decide(asked.id, PermissionDecisionKind::Approved);
            }
            assert_eq!(run.join().unwrap().status, Status::Completed);
        });
        assert!(made.exists(), "{of_user:?}");
    }
}

#[test]
fn runs_and_the_user_hear_of_their_own_subagents_only() {
    for is_of_run in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let may_end = Arc::new(AtomicBool::new(false));
        let ends = Arc::clone(&may_end);
        let (tells, told) = std::sync::mpsc::channel();
        let mut has_spawned = false;
        let runtime = open(home.path(), move |request| {
            if is_of_subagent(request) {
                return match ends.load(Ordering::SeqCst) {
                    true => text("found it"),
                    false => look_a_while(),
                };
            }
            if request.request.messages.last().unwrap().role != AgentRole::User {
                return model_error();
            }
            if !std::mem::replace(&mut has_spawned, true) {
                return spawn_in_background();
            }
            tells.send(prompt(request).contains("found it")).unwrap();
            text("done")
        });
        let chat = create_conversation(&runtime);
        for id in [FLOW, "other"] {
            runtime.save_automation(in_conversation(id, &chat)).unwrap();
        }
        let run_of = |id| runtime.run_automation_now(id).unwrap().status;
        let run = || run_of(FLOW);
        let ask = || runtime.run_conversation_prompt(&chat, "mine");
        let others_turns = || {
            match is_of_run {
                true => drop(ask().unwrap()),
                false => assert_eq!(run(), Status::Completed),
            }
            assert_eq!(run_of("other"), Status::Completed);
        };
        match is_of_run {
            true => assert_eq!(run(), Status::Failed),
            false => drop(ask().unwrap_err()),
        }

        others_turns();
        let state = || status_of_subagent(&runtime, &chat);
        until_subagent_runs(&runtime, &chat);
        may_end.store(true, Ordering::SeqCst);
        eventually(|| (state() == Some(SubAgentRunStatus::Completed)).then_some(()));
        others_turns();
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [false; 4]);

        match is_of_run {
            true => assert_eq!(run(), Status::Completed),
            false => drop(ask().unwrap()),
        }
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [false, true]);
    }
}

#[test]
fn a_stopped_subagent_leads_to_no_further_turn() {
    for is_of_run in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (asks, asked) = std::sync::mpsc::channel();
        let mut has_spawned = false;
        let runtime = open(home.path(), move |request| {
            if is_of_subagent(request) {
                return look_a_while();
            }
            if !std::mem::replace(&mut has_spawned, true) {
                return spawn_in_background();
            }
            if request.request.messages.last().unwrap().role != AgentRole::User {
                return if is_of_run { touch() } else { model_error() };
            }
            asks.send(prompt(request)).unwrap();
            text("done")
        });
        let chat = create_conversation(&runtime);
        for id in [FLOW, "other"] {
            let mut automation = in_conversation(id, &chat);
            automation.permission_mode = Some(LiliaPermissionMode::Ask);
            runtime.save_automation(automation).unwrap();
        }
        let run = |id| runtime.run_automation_now(id).unwrap().status;
        if is_of_run {
            assert_eq!(run(FLOW), Status::Waiting);
            let id = only_run(&runtime).id;
            runtime.turn_executor().cancel_run(&id).unwrap();
        } else {
            runtime.run_conversation_prompt(&chat, "mine").unwrap_err();
            runtime.interrupt_conversation(&chat).unwrap();
        }
        let state = status_of_subagent(&runtime, &chat);
        assert_eq!(state, Some(SubAgentRunStatus::Cancelled));
        // Its thread ends a little later.
        std::thread::sleep(Duration::from_millis(500));

        runtime.run_conversation_prompt(&chat, "next").unwrap();
        for id in ["other", FLOW] {
            assert_eq!(run(id), Status::Completed);
        }
        assert_eq!(
            asked.try_iter().collect::<Vec<_>>(),
            ["next", "other", FLOW]
        );
    }
}

#[test]
fn a_result_that_a_stopped_turn_did_not_use_reaches_the_next_one() {
    let home = tempfile::tempdir().unwrap();
    let may_end = Arc::new(AtomicBool::new(false));
    let ends = Arc::clone(&may_end);
    let (tells, told) = std::sync::mpsc::channel();
    let mut has_spawned = false;
    let runtime = open(home.path(), move |request| {
        if is_of_subagent(request) {
            let messages = serde_json::to_string(&request.request.messages).unwrap();
            return match ends.load(Ordering::SeqCst) && messages.contains("be quick") {
                true => text("found it"),
                false => look_a_while(),
            };
        }
        if !std::mem::replace(&mut has_spawned, true) {
            let tasks = json!([{ "prompt": "be quick" }, { "prompt": "work" }]);
            let input = json!({ "tasks": tasks, "background": true });
            return tool_call("spawn", "subagent.spawn", input);
        }
        tells.send(prompt(request).contains("found it")).unwrap();
        text("done")
    });
    let chat = create_conversation(&runtime);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| runtime.run_conversation_prompt(&chat, "mine"));
        assert!(!told.recv_timeout(Duration::from_secs(30)).unwrap());
        // The turn starts to wait for both.
        std::thread::sleep(Duration::from_millis(500));
        may_end.store(true, Ordering::SeqCst);
        eventually(|| {
            let subagents = runtime.conversation_subagents(&chat).unwrap();
            let mut states = subagents.into_iter().map(|subagent| subagent.status);
            states
                .any(|state| state == SubAgentRunStatus::Completed)
                .then_some(())
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!turn.is_finished());
        runtime.interrupt_conversation(&chat).unwrap();
        let _ = turn.join().unwrap();
    });
    assert_eq!(told.try_iter().count(), 0);

    runtime.run_conversation_prompt(&chat, "next").unwrap();

    assert_eq!(told.try_iter().collect::<Vec<_>>(), [false, true]);
}

#[test]
fn a_run_neither_sees_nor_stops_a_subagent_of_the_user() {
    let home = tempfile::tempdir().unwrap();
    let id = Arc::new(Mutex::new(String::new()));
    let (of_user, results) = (Arc::clone(&id), Arc::new(Mutex::new(Vec::new())));
    let seen = Arc::clone(&results);
    let runtime = open(home.path(), move |request| {
        if is_of_subagent(request) {
            return look_a_while();
        }
        let last = request.request.messages.last().unwrap();
        if prompt(request) != FLOW {
            return match last.role {
                AgentRole::User => spawn_in_background(),
                _ => model_error(),
            };
        }
        if last.role == AgentRole::User {
            return tool_call("list", "subagent.list", json!({}));
        }
        let mut seen = seen.lock().unwrap();
        let mut messages = request.request.messages.iter().rev();
        let result = messages.find(|message| message.role == AgentRole::Tool);
        seen.push(result.unwrap().content.clone());
        let id = json!({ "subagent_id": *of_user.lock().unwrap() });
        match seen.len() {
            1 => tool_call("cancel", "subagent.cancel", id),
            _ => text("done"),
        }
    });
    let chat = create_conversation(&runtime);
    runtime.run_conversation_prompt(&chat, "mine").unwrap_err();
    let child = runtime.conversation_subagents(&chat).unwrap().remove(0);
    id.lock().unwrap().clone_from(&child.subagent_id);
    runtime
        .save_automation(in_conversation(FLOW, &chat))
        .unwrap();

    let ended = runtime.run_automation_now(FLOW).unwrap();

    assert_eq!(ended.status, Status::Completed);
    let results = results.lock().unwrap();
    assert_eq!(results.len(), 2);
    let listed: serde_json::Value = serde_json::from_str(&results[0]).unwrap();
    assert_eq!(listed, json!({ "subagents": [] }));
    let state = || status_of_subagent(&runtime, &chat);
    until_subagent_runs(&runtime, &chat);
    assert!(runtime.abort_subagent(&chat, &child.subagent_id).unwrap());
    assert_eq!(state(), Some(SubAgentRunStatus::Cancelled));
}

#[test]
fn ending_a_run_at_work_leaves_a_subagent_of_the_user_alone() {
    for deletes in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (works, is_at_work) = std::sync::mpsc::channel();
        let runtime = open(home.path(), move |request| {
            if is_of_subagent(request) {
                return look_a_while();
            }
            if prompt(request) == FLOW {
                works.send(()).unwrap();
                return look_a_while();
            }
            match request.request.messages.last().unwrap().role {
                AgentRole::User => spawn_in_background(),
                _ => model_error(),
            }
        });
        let chat = create_conversation(&runtime);
        runtime.run_conversation_prompt(&chat, "mine").unwrap_err();
        runtime
            .save_automation(in_conversation(FLOW, &chat))
            .unwrap();
        std::thread::scope(|scope| {
            let executor = runtime.turn_executor();
            let run = scope.spawn(move || executor.run_automation_now(FLOW));
            is_at_work.recv().unwrap();
            if deletes {
                runtime.delete_automation(FLOW).unwrap();
            } else {
                let id = only_run(&runtime).id;
                runtime.turn_executor().cancel_run(&id).unwrap();
            }
            let ended = run.join().unwrap();
            assert!(ended.is_err() || ended.unwrap().status == Status::Cancelled);
        });
        let state = || status_of_subagent(&runtime, &chat);
        until_subagent_runs(&runtime, &chat);
        runtime.interrupt_conversation(&chat).unwrap();
        assert_eq!(state(), Some(SubAgentRunStatus::Cancelled));
    }
}

#[test]
fn deleting_closes_the_turn_that_an_earlier_ending_left_open() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| touch());
    let chat = create_conversation(&runtime);
    let mut automation = in_conversation(FLOW, &chat);
    automation.permission_mode = Some(LiliaPermissionMode::Ask);
    runtime.save_automation(automation).unwrap();
    let run = runtime.run_automation_now(FLOW).unwrap();
    assert_eq!(run.status, Status::Waiting);
    let id = only_run(&runtime).id;
    let clock = WorkflowClock {
        now: now_ms() as i64,
        next_minute_of_day: &|_, _| None,
    };
    let store = runtime.product_store();
    let ended = store.transact(|tx| workflow::cancel_run(tx, &clock, &id));
    assert!(ended.unwrap().is_some());

    runtime.delete_automation(FLOW).unwrap();

    let state = runtime.run_states().state(&chat);
    assert_eq!(state, ConversationRunState::Idle);
    let pending = runtime.conversation_pending_approvals(&chat).unwrap();
    assert!(pending.is_empty());
}

#[test]
fn ending_a_waiting_run_ends_its_subagent() {
    for deletes in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let runtime = open(home.path(), |request| {
            if is_of_subagent(request) {
                return look_a_while();
            }
            match request.request.messages.last().unwrap().role {
                AgentRole::User => spawn_in_background(),
                _ => touch(),
            }
        });
        let chat = create_conversation(&runtime);
        let mut automation = in_conversation(FLOW, &chat);
        automation.permission_mode = Some(LiliaPermissionMode::Ask);
        runtime.save_automation(automation).unwrap();
        let run = runtime.run_automation_now(FLOW).unwrap();
        assert_eq!(run.status, Status::Waiting);
        until_subagent_runs(&runtime, &chat);

        if deletes {
            runtime.delete_automation(FLOW).unwrap();
        } else {
            let id = only_run(&runtime).id;
            runtime.turn_executor().cancel_run(&id).unwrap();
        }

        let cancelled = SubAgentRunStatus::Cancelled;
        assert_eq!(status_of_subagent(&runtime, &chat), Some(cancelled));
    }
}

/// Makes with `Bypass`, checks, and asks the user.
fn makes_without_asking() -> SaveAutomationInput {
    let mut steps = checked();
    steps[0] = agent("make", Some(LiliaPermissionMode::Bypass));
    flow(steps)
}

#[test]
fn what_the_user_lowered_for_a_step_holds_for_its_later_attempts() {
    let home = tempfile::tempdir().unwrap();
    let (asked, was_asked) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
    let (tries, tried) = std::sync::mpsc::channel();
    let mut attempt = 0;
    let runtime = open(home.path(), move |request| {
        let prompt = prompt(request);
        if prompt.starts_with("do check") {
            return text(if attempt == 1 { PROBLEMS } else { FINE });
        }
        if request.request.messages.last().unwrap().role != AgentRole::User {
            return text("made it");
        }
        attempt += 1;
        match attempt {
            1 => {
                asked.send(()).unwrap();
                may_go_on.recv().unwrap();
                text("made it")
            }
            // The user sends it back, which fails, and tries again.
            3 => model_error(),
            _ => {
                tries.send(()).unwrap();
                touch()
            }
        }
    });
    runtime.save_automation(makes_without_asking()).unwrap();
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        let run = scope.spawn(move || executor.run_automation_now(FLOW));
        was_asked.recv().unwrap();
        let chat = conversation(&only_run(&runtime));
        let read_only = LiliaPermissionMode::ReadOnly;
        let set = runtime.set_conversation_lilia_permission_mode(&chat, read_only);
        set.unwrap();
        let set =
            runtime.set_conversation_lilia_permission_mode(&chat, LiliaPermissionMode::Bypass);
        set.unwrap();
        go_on.send(()).unwrap();
        assert_eq!(run.join().unwrap().unwrap().status, Status::Waiting);
    });
    let sent_back = RunDecision::SendBack("more".into());
    let run = decide(&runtime, &only_run(&runtime), sent_back);
    assert_eq!(run.status, Status::Failed);

    let run = decide(&runtime, &run, RunDecision::Retry);

    assert_eq!(run.status, Status::Waiting);
    assert_eq!(tried.try_iter().count(), 2);
    assert!(!home.path().join("workspace/made.txt").exists());
}

#[test]
fn what_the_user_lowered_between_two_attempts_of_a_step_holds_for_the_next() {
    let home = tempfile::tempdir().unwrap();
    let mut makes = 0;
    let runtime = open(home.path(), move |request| {
        if prompt(request).starts_with("do check") {
            return text(FINE);
        }
        makes += 1;
        if makes == 1 { text("made it") } else { touch() }
    });
    runtime.save_automation(makes_without_asking()).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let run = only_run(&runtime);
    let chat = run.steps[0].conversation_id.clone().unwrap();
    let ask = LiliaPermissionMode::Ask;
    let set = runtime.set_conversation_lilia_permission_mode(&chat, ask);
    set.unwrap();

    let run = decide(&runtime, &run, RunDecision::SendBack("more".into()));

    assert_eq!(run.steps.last().unwrap().waits_for, Some(StepWait::Answer));
    assert!(!home.path().join("workspace/made.txt").exists());
}

#[test]
fn a_request_of_a_run_that_was_ended_cannot_be_answered_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| touch());
    runtime
        .save_automation(flow(vec![agent("a", None)]))
        .unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let run = only_run(&runtime);
    // The program ended before it could close the turn.
    let mut ended = run.clone();
    ended.status = Status::Cancelled;
    let step = ended.steps.last_mut().unwrap();
    (step.status, step.waits_for) = (Status::Cancelled, None);
    let store = runtime.product_store();
    store
        .transact(|tx| tx.update_workflow_run(&run, &ended))
        .unwrap();
    drop(runtime);

    let runtime = open(home.path(), |_| text("done"));

    let chat = conversation(&run);
    let pending = runtime.conversation_pending_approvals(&chat).unwrap();
    assert!(pending.is_empty());
    assert_eq!(
        runtime.run_states().state(&chat),
        ConversationRunState::Idle
    );
    runtime.run_conversation_prompt(&chat, "hello").unwrap();
}

#[test]
fn an_automation_waits_until_its_conversation_is_free() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |request| {
        let is_asked = request.request.messages.last().unwrap().role == AgentRole::User;
        match prompt(request).as_str() {
            "asks" | "chat" if is_asked => touch(),
            prompt => text(prompt),
        }
    });
    let chat = create_conversation(&runtime);
    runtime
        .set_conversation_lilia_permission_mode(&chat, LiliaPermissionMode::Ask)
        .unwrap();
    runtime
        .save_automation(in_conversation("asks", &chat))
        .unwrap();
    let service = runtime.automation_service();
    let (told, news) = std::sync::mpsc::channel();
    let is_due = {
        let service = Arc::clone(&service);
        move || {
            let now = now_ms();
            let next = service.next_due_at(now).unwrap();
            next.is_some_and(|at| at <= now)
        }
    };
    service.set_listener(Some(Arc::new({
        let is_due = is_due.clone();
        move || {
            let _ = told.send(is_due());
        }
    })));
    let wait_until_due = || {
        while !news.recv_timeout(Duration::from_secs(60)).unwrap() {}
    };
    let approve = || answer(&runtime, &chat, PermissionDecisionKind::Approved);
    support::run_due(&runtime);
    runtime
        .save_automation(in_conversation("waits", &chat))
        .unwrap();

    let started = |id: &str| {
        let runs = runs(&runtime);
        let mut of_automation = runs.iter().filter(|run| run.workflow_id.as_str() == id);
        of_automation.next().map(|run| run.status)
    };
    assert!(!is_due());
    assert_eq!(support::run_due(&runtime), []);
    let refused = runtime.run_automation_now("waits").unwrap_err();
    assert!(refused.user_message().contains("所用的会话"));
    assert_eq!(started("waits"), None);
    news.try_iter().for_each(drop);
    approve();
    wait_until_due();
    support::run_due(&runtime);
    assert_eq!(started("asks"), Some(Status::Completed));
    assert_eq!(started("waits"), Some(Status::Completed));

    // The same goes for a turn of the user.
    runtime.delete_automation("waits").unwrap();
    let executor = runtime.turn_executor();
    executor.run_conversation_prompt(&chat, "chat").unwrap();
    runtime
        .save_automation(in_conversation("waits", &chat))
        .unwrap();
    let mut on_event = in_conversation("event", &chat);
    on_event.on_event = Some(TaskEvent::Done);
    runtime.save_automation(on_event).unwrap();
    let done = TaskChange::SetStatus {
        status: ProductTaskStatus::Done,
        blocked_reason: None,
    };
    change(&runtime, &task(&runtime, "finished"), done);
    support::run_due(&runtime);
    assert!(!is_due());
    assert_eq!(support::run_due(&runtime), []);
    news.try_iter().for_each(drop);
    approve();
    wait_until_due();
    support::run_due(&runtime);
    support::run_due(&runtime);
    assert_eq!(started("waits"), Some(Status::Completed));
    assert_eq!(started("event"), Some(Status::Completed));
    service.set_listener(None);
}

#[test]
fn a_step_behind_a_turn_that_begins_to_wait_stays_due() {
    let home = tempfile::tempdir().unwrap();
    let (asked, was_asked) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel();
    let runtime = open(home.path(), move |request| {
        let is_asked = request.request.messages.last().unwrap().role == AgentRole::User;
        match prompt(request).as_str() {
            "chat" if is_asked => {
                asked.send(()).unwrap();
                may_go_on.recv().unwrap();
                touch()
            }
            prompt => text(prompt),
        }
    });
    let chat = create_conversation(&runtime);
    let ask = LiliaPermissionMode::Ask;
    runtime
        .set_conversation_lilia_permission_mode(&chat, ask)
        .unwrap();
    runtime
        .save_automation(in_conversation("waits", &chat))
        .unwrap();
    let service = runtime.automation_service();
    for is_scheduled in [true, false] {
        let (started, is_started) = std::sync::mpsc::channel::<()>();
        let (chats, may_go_in) = std::sync::mpsc::channel::<()>();
        // The user is faster than the run, which found the conversation free.
        let news = Mutex::new(Some((started, may_go_in)));
        service.set_listener(Some(Arc::new(move || {
            let first = news.lock().unwrap().take();
            if let Some((started, may_go_in)) = first {
                started.send(()).unwrap();
                may_go_in.recv().unwrap();
            }
        })));
        std::thread::scope(|scope| {
            let run = scope.spawn(|| match is_scheduled {
                true => drop(support::run_due(&runtime)),
                false => {
                    let run = runtime.run_automation_now("waits").unwrap();
                    assert_eq!((run.status, run.error), (Status::Running, None));
                    assert_eq!(run.run_status, AutomationRunStatus::Queued);
                }
            });
            is_started.recv().unwrap();
            let chat = scope.spawn(|| runtime.run_conversation_prompt(&chat, "chat"));
            was_asked.recv().unwrap();
            chats.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            assert!(!run.is_finished());
            go_on.send(()).unwrap();
            run.join().unwrap();
            chat.join().unwrap().unwrap();
        });
        service.set_listener(None);

        let run = runs(&runtime).remove(0);
        assert_eq!(run.status, Status::Running);
        assert_eq!(run.steps.last().unwrap().status, Status::Queued);
        let state = || runtime.run_states().state(&chat);
        assert_eq!(state(), ConversationRunState::WaitingUser);
        assert_eq!(support::run_due(&runtime), []);

        answer(&runtime, &chat, PermissionDecisionKind::Approved);
        support::run_due(&runtime);
        let after = runs(&runtime).remove(0);
        assert_eq!(after.id, run.id);
        assert_eq!(after.status, Status::Completed);
        assert_eq!(after.steps.len(), 1);
    }
}

#[test]
fn ending_a_run_leaves_the_turn_of_the_user_alone() {
    let home = tempfile::tempdir().unwrap();
    let release = Arc::new(Mutex::new(()));
    let held = Arc::clone(&release);
    let (asked, was_asked) = std::sync::mpsc::channel();
    let runtime = open(home.path(), move |request| {
        let prompt = prompt(request);
        asked.send(prompt.clone()).unwrap();
        if prompt == "chat" {
            drop(held.lock().unwrap());
        }
        text(&prompt)
    });
    let question = ConfirmStep {
        question: "ok?".into(),
        send_back_to: Some("make".into()),
    };
    let steps = vec![
        agent("make", None),
        step("confirm", WorkflowAction::Confirm(question)),
    ];
    let executor = runtime.turn_executor();
    for deletes in [false, true] {
        runtime.save_automation(flow(steps.clone())).unwrap();
        runtime.run_automation_now(FLOW).unwrap();
        let run = runs(&runtime).remove(0);
        let chat = run.steps[0].conversation_id.clone().unwrap();
        was_asked.recv().unwrap();
        let hold = release.lock().unwrap();
        std::thread::scope(|scope| {
            let user = scope.spawn(|| executor.run_conversation_prompt(&chat, "chat"));
            was_asked.recv().unwrap();
            let last = run.steps.last().unwrap();
            let send_back = RunDecision::SendBack("once more".into());
            executor
                .decide_run(&run.id, &last.step_id, last.attempt, &send_back)
                .unwrap();
            let sent_back = scope.spawn(|| executor.execute_run(&run.id).unwrap());
            eventually(|| {
                let run = runtime.product_store().get_workflow_run(&run.id).unwrap()?;
                (run.steps.last()?.status == Status::Running).then_some(())
            });

            let later = scope.spawn(|| executor.run_conversation_prompt(&chat, "later"));
            std::thread::sleep(Duration::from_millis(50));

            if deletes {
                runtime.delete_automation(FLOW).unwrap();
            } else {
                executor.cancel_run(&run.id).unwrap();
            }
            drop(hold);

            let ended = user.join().unwrap().unwrap();
            assert_eq!(ended.status, AgentRunStatus::Completed);
            let ended = later.join().unwrap().unwrap();
            assert_eq!(ended.status, AgentRunStatus::Completed);
            assert_eq!(was_asked.recv().unwrap(), "later");
            let status = sent_back.join().unwrap().map(|run| run.status);
            assert_eq!(status, (!deletes).then_some(Status::Cancelled));
        });
        assert!(was_asked.try_recv().is_err(), "the ended turn began");
    }
}

#[test]
fn ending_a_run_stops_its_turn_and_ignores_what_it_still_says() {
    let home = tempfile::tempdir().unwrap();
    let (started, wait_started) = std::sync::mpsc::channel();
    let release = Arc::new(Mutex::new(()));
    let held = Arc::clone(&release);
    let runtime = open(home.path(), move |request| {
        if prompt(request).starts_with("do ask") {
            return touch();
        }
        started.send(()).unwrap();
        drop(held.lock().unwrap());
        text("too late")
    });
    let mut input = flow(vec![agent("one", None), agent("two", None)]);
    runtime.save_automation(input.clone()).unwrap();
    let executor = runtime.turn_executor();
    let hold = release.lock().unwrap();
    let running = std::thread::spawn({
        let executor = executor.clone();
        move || executor.run_automation_now(FLOW).unwrap()
    });
    wait_started.recv().unwrap();

    let ended = executor
        .cancel_run(&only_run(&runtime).id)
        .unwrap()
        .unwrap();
    drop(hold);
    running.join().unwrap();

    assert_eq!(attempts(&ended), [("one", Status::Cancelled)]);
    assert_eq!(only_run(&runtime), ended);

    runtime.delete_automation(FLOW).unwrap();
    input.steps = vec![
        agent("ask", Some(LiliaPermissionMode::Ask)),
        agent("two", None),
    ];
    runtime.save_automation(input).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let waiting = only_run(&runtime);
    let chat = conversation(&waiting);
    let state = || runtime.run_states().state(&chat);
    assert_eq!(state(), ConversationRunState::WaitingUser);
    let ended = executor.cancel_run(&waiting.id).unwrap().unwrap();
    assert_eq!(ended.status, Status::Cancelled);
    assert_eq!(state(), ConversationRunState::Idle);
    let pending = runtime.conversation_pending_approvals(&chat).unwrap();
    assert!(pending.is_empty());
    assert_eq!(only_run(&runtime), ended);
    assert_eq!(needs_user(&runtime), []);
}

#[test]
fn the_limit_holds_over_all_steps_and_the_user_can_raise_it() {
    let home = tempfile::tempdir().unwrap();
    let mut asked = 0;
    // Each request costs $3.
    let runtime = open(home.path(), move |_| {
        asked += 1;
        reply(
            &format!("answer {asked}"),
            Vec::new(),
            AgentUsage::new(1_000_000, 0),
        )
    });
    let mut input = flow(vec![
        agent("one", None),
        agent("two", None),
        agent("three", None),
    ]);
    input.cost_limit_cents = Some(500);
    runtime.save_automation(input).unwrap();

    runtime.run_automation_now(FLOW).unwrap();

    let run = only_run(&runtime);
    assert_eq!(
        run.steps.last().unwrap().waits_for,
        Some(StepWait::CostLimit)
    );
    let view = runtime.run_view(&run.id).unwrap().unwrap();
    assert_eq!((view.spent_usd, view.cost_limit_cents), (6.0, Some(500)));
    let subject = AttentionSubject::Run(run.id.clone());
    let limit = (subject, AttentionReason::LimitReached);
    assert_eq!(needs_user(&runtime), [limit]);
    let executor = runtime.turn_executor();
    executor.set_run_cost_limit(&run.id, Some(900)).unwrap();
    let run = decide(&runtime, &run, RunDecision::Retry);
    assert_eq!(run.status, Status::Completed, "{run:?}");

    assert!(executor.set_run_cost_limit(&run.id, Some(100)).is_err());
    assert_eq!(only_run(&runtime).cost_limit_cents, Some(900));
}

#[test]
fn a_run_in_a_deleted_project_says_why_it_failed() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| text("done"));
    let mut input = flow(vec![agent("one", None), agent("two", None)]);
    input.project_id = Some("deleted".into());
    runtime.save_automation(input).unwrap();

    runtime.run_automation_now(FLOW).unwrap();

    let run = only_run(&runtime);
    assert_eq!(run.status, Status::Failed);
    let error = run.steps[0].error.as_deref();
    assert_eq!(error, Some("项目已删除。"));
}

#[test]
fn a_run_of_a_deleted_task_does_not_go_on() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| text(FINE));
    let task = task(&runtime, "one");
    let executor = runtime.turn_executor();
    let run = executor.start_task_flow(&task.id, None).unwrap();
    let run = executor.execute_run(&run.id).unwrap().unwrap();
    assert_eq!(run.status, Status::Waiting);
    let before = runtime.product_service().task(&task.id).unwrap();
    change(&runtime, &before, TaskChange::Delete);

    let view = runtime.run_view(&run.id).unwrap().unwrap();
    assert!(view.is_task_deleted);
    assert_eq!(view.actions, [RunAction::End]);
    let last = run.steps.last().unwrap();
    let decided = executor.decide_run(&run.id, &last.step_id, last.attempt, &RunDecision::Approve);
    assert!(decided.is_err());
    assert_eq!(only_run(&runtime).status, Status::Waiting);
}

#[test]
fn a_single_step_at_its_limit_waits_and_says_what_it_cost() {
    let home = tempfile::tempdir().unwrap();
    let (asked, wait_asked) = std::sync::mpsc::channel();
    let (go_on, wait) = std::sync::mpsc::channel();
    let mut requests = 0;
    // Each request costs $3.
    let runtime = open(home.path(), move |_| {
        requests += 1;
        asked.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(60)).unwrap();
        let calls = match requests {
            1 | 2 => look().unwrap().tool_calls,
            _ => Vec::new(),
        };
        reply("answer", calls, AgentUsage::new(1_000_000, 0))
    });
    runtime
        .save_automation(SaveAutomationInput {
            id: Some(FLOW.into()),
            name: "Flow".into(),
            prompt: "look around".into(),
            interval_secs: 86_400,
            cost_limit_cents: Some(500),
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    let executor = runtime.turn_executor();
    let running = std::thread::spawn({
        let executor = executor.clone();
        move || executor.run_automation_now(FLOW).unwrap()
    });
    let next = || wait_asked.recv_timeout(Duration::from_secs(60)).unwrap();
    let spent = || {
        let run = only_run(&runtime).id;
        runtime.run_view(&run).unwrap().unwrap().spent_usd
    };
    next();
    assert_eq!(spent(), 0.0);
    go_on.send(()).unwrap();
    next();
    assert_eq!(spent(), 3.0);
    go_on.send(()).unwrap();
    running.join().unwrap();

    let run = only_run(&runtime);
    let wait = run.steps.last().unwrap().waits_for;
    assert_eq!(
        (run.status, wait),
        (Status::Waiting, Some(StepWait::CostLimit))
    );
    let view = runtime.run_view(&run.id).unwrap().unwrap();
    assert_eq!((view.spent_usd, view.cost_limit_cents), (6.0, Some(500)));
    assert_eq!(view.actions, [RunAction::Retry, RunAction::End]);
    let subject = AttentionSubject::Run(run.id.clone());
    assert_eq!(
        needs_user(&runtime),
        [(subject, AttentionReason::LimitReached)]
    );

    executor.set_run_cost_limit(&run.id, Some(1_000)).unwrap();
    go_on.send(()).unwrap();
    let run = decide(&runtime, &run, RunDecision::Retry);
    assert_eq!(run.status, Status::Completed, "{run:?}");
    let view = runtime.run_view(&run.id).unwrap().unwrap();
    assert!(!view.has_unpriced);
    assert_eq!((view.spent_usd, view.actions), (9.0, Vec::new()));
}

#[test]
fn of_two_retries_in_a_conversation_only_one_is_accepted() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| {
        reply(
            "",
            look().unwrap().tool_calls,
            AgentUsage::new(1_000_000, 0),
        )
    });
    let executor = runtime.turn_executor();
    for round in 0..10 {
        let chat = create_conversation(&runtime);
        let ids = ["a", "b"].map(|name| format!("{name}{round}"));
        let waiting = ids.clone().map(|id| {
            let mut input = in_conversation(&id, &chat);
            input.cost_limit_cents = Some(1);
            runtime.save_automation(input).unwrap();
            runtime.run_automation_now(&id).unwrap();
            let mut runs = runs(&runtime).into_iter();
            let run = runs.find(|run| run.workflow_id.as_str() == id).unwrap();
            executor.set_run_cost_limit(&run.id, Some(500)).unwrap()
        });
        let begin = std::sync::Barrier::new(2);
        let accepted = std::thread::scope(|scope| {
            let retry = |run: &ProductWorkflowRun| {
                let step = run.steps.last().unwrap().clone();
                let (executor, begin, id) = (&executor, &begin, run.id.clone());
                scope.spawn(move || {
                    begin.wait();
                    let retry = &RunDecision::Retry;
                    let decided = executor.decide_run(&id, &step.step_id, step.attempt, retry);
                    decided.is_ok()
                })
            };
            let retries = [retry(&waiting[0]), retry(&waiting[1])];
            retries.map(|retry| retry.join().unwrap())
        });
        assert_eq!(accepted.iter().filter(|it| **it).count(), 1);
        for run in &waiting {
            executor.cancel_run(&run.id).unwrap();
        }
    }
}

fn look() -> Reply {
    tool_call("look", "workspace.list_dir", json!({ "path": "." }))
}

#[test]
fn several_automations_run_at_once_but_not_in_the_same_conversation() {
    let home = tempfile::tempdir().unwrap();
    let release = Arc::new(Mutex::new(()));
    let held = Arc::clone(&release);
    let runtime = open(home.path(), move |request| {
        drop(held.lock().unwrap());
        text(&prompt(request))
    });
    let shared = runtime
        .create_conversation(Some(&project(&runtime)), "shared")
        .unwrap();
    for (id, conversation) in [("a", Some(&shared)), ("b", None), ("c", Some(&shared))] {
        runtime
            .save_automation(SaveAutomationInput {
                id: Some(id.into()),
                name: id.into(),
                prompt: id.into(),
                conversation_id: conversation.map(|one| one.id.as_str().to_owned()),
                interval_secs: 86_400,
                enabled: true,
                ..Default::default()
            })
            .unwrap();
    }
    let (report, reports) = std::sync::mpsc::channel();
    let start_due = || {
        let report = report.clone();
        let executor = runtime.turn_executor();
        executor.start_due_automations(move |ended| report.send(ended.unwrap()).unwrap());
    };
    let next_ended = || {
        let run = reports.recv_timeout(Duration::from_secs(60));
        let run = run.unwrap().unwrap();
        (run.summary, run.status)
    };

    let hold = release.lock().unwrap();
    start_due();
    let at_work = eventually(|| {
        let runs = runs(&runtime);
        let at_work = runs.iter().filter(|run| {
            let step = run.steps.last().unwrap();
            step.status == Status::Running
        });
        (at_work.count() == 2).then_some(runs)
    });
    assert_eq!(at_work.len(), 2, "one waits for the conversation");
    drop(hold);
    let mut ended = [next_ended(), next_ended()];
    ended.sort_by(|one, other| one.0.cmp(&other.0));
    assert_eq!(
        ended,
        ["a", "b"].map(|said| (said.to_owned(), Status::Completed))
    );
    start_due();
    assert_eq!(next_ended(), ("c".to_owned(), Status::Completed));
}

/// Two automations of two steps whose first turns go on until they are stopped.
#[test]
fn closing_interrupts_the_runs_and_the_next_start_can_go_on_with_them() {
    let home = tempfile::tempdir().unwrap();
    let (started, wait_started) = std::sync::mpsc::channel();
    let runtime = open(home.path(), move |request| {
        started.send(prompt(request)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        look()
    });
    for id in ["a", "b"] {
        let mut input = flow(vec![agent(id, None), agent("later", None)]);
        input.id = Some(id.into());
        runtime.save_automation(input).unwrap();
    }
    let executor = runtime.turn_executor();
    executor.start_due_automations(|_| {});
    let mut at_work = HashSet::new();
    while at_work.len() < 2 {
        let asked = wait_started.recv_timeout(Duration::from_secs(60));
        at_work.insert(asked.unwrap());
    }

    executor.close_automations(Duration::from_secs(60));

    let interrupted = |runtime: &LiliaHarnessRuntime| {
        let runs = runs(runtime);
        runs.len() == 2
            && runs.iter().all(|run| {
                run.status == Status::Interrupted
                    && run.steps.len() == 1
                    && run.steps[0].status == Status::Interrupted
                    && run.steps[0].error.is_none()
            })
    };
    assert!(interrupted(&runtime), "{:?}", runs(&runtime));
    drop((executor, runtime));
    support::wait_until_released(home.path());
    let runtime = open(home.path(), |_| text("done"));
    assert!(interrupted(&runtime), "{:?}", runs(&runtime));
    let run = runs(&runtime).remove(0);
    let run = decide(&runtime, &run, RunDecision::Retry);
    assert_eq!(run.status, Status::Completed);
}

#[test]
fn a_task_goes_through_the_built_in_flow_with_an_agent_per_role() {
    let home = tempfile::tempdir().unwrap();
    let other = ScriptedAdapter::with_script(|_| text(FINE));
    let runtime = open(home.path(), |request| {
        let prompt = prompt(request);
        text(if prompt.starts_with("测试") {
            FINE
        } else {
            "made it"
        })
    });
    let providers = runtime.shared_engine();
    let registered = other.config("other", "other-model");
    providers.upsert_provider(registered).unwrap();
    let mut spec = LiliaProfileSpec::default_for_mode(LiliaMode::Standard);
    spec.provider_instance_id = "other".into();
    spec.model_id = "other-model".into();
    runtime.save_custom_profile("reviewer", &spec).unwrap();
    let first = task(&runtime, "first");
    let set = |runtime: &LiliaHarnessRuntime, agent: &str| {
        let role = ProductRole::Review;
        let agent = Some(agent.to_owned());
        change(runtime, &first, TaskChange::SetRoleAgent { role, agent });
    };
    let executor = runtime.turn_executor();
    let refused = |agent: &str| {
        set(&runtime, agent);
        let error = executor.start_task_flow(&first.id, None).unwrap_err();
        assert!(runs(&runtime).is_empty());
        error.to_string()
    };
    assert!(refused("nobody").contains("审查：这个代理已被删除"));
    set(&runtime, "reviewer");

    let run = executor.start_task_flow(&first.id, None).unwrap();
    assert!(executor.start_task_flow(&first.id, None).is_err());
    let second = task(&runtime, "second");
    let parallel = executor.start_task_flow(&second.id, None).unwrap();
    // Counts for later runs only.
    set(&runtime, "nobody");
    let run = executor.execute_run(&run.id).unwrap().unwrap();

    assert_eq!(other.requests().len(), 1);
    assert_eq!(
        run.steps.last().unwrap().waits_for,
        Some(StepWait::Confirmation)
    );
    let question = AttentionReason::Confirmation("结果是否符合要求？".into());
    let subject = AttentionSubject::Run(run.id.clone());
    assert_eq!(needs_user(&runtime), [(subject, question)]);
    for step in run
        .steps
        .iter()
        .filter(|step| step.conversation_id.is_some())
    {
        let id = step.conversation_id.as_ref().unwrap();
        let chat = runtime.product_store().get_conversation(id).unwrap();
        assert_eq!(chat.workflow_run_id.as_ref(), Some(&run.id));
        assert_eq!(chat.task_id.as_ref(), Some(&first.id));
    }
    let run = decide(&runtime, &run, RunDecision::Approve);
    assert_eq!(run.status, Status::Completed);
    let view = runtime.run_view(&run.id).unwrap().unwrap();
    let results: Vec<_> = view
        .steps
        .iter()
        .map(|step| step.attempt.as_ref().unwrap().result.as_str())
        .collect();
    let expected = [
        "made it",
        "looked at it",
        "",
        "looked at it",
        "结果是否符合要求？",
        "made it",
    ];
    assert_eq!(results, expected);
    assert_eq!(view.steps[1].agent.as_deref(), Some("reviewer"));

    assert!(providers.remove_provider("other").unwrap());
    set(&runtime, "reviewer");
    let error = runtime.turn_executor().start_task_flow(&first.id, None);
    assert!(
        error
            .unwrap_err()
            .to_string()
            .contains("审查：这个代理的模型已被删除")
    );
    let agents = runtime.turn_executor().task_agents(&first.id).unwrap();
    assert!(agents[&ProductRole::Review].1.is_some());
    let still = runtime.product_store().get_workflow_run(&parallel.id);
    assert_eq!(still.unwrap().unwrap(), parallel);
}

#[test]
fn a_retry_without_an_agent_for_the_role_asks_the_default_one() {
    let home = tempfile::tempdir().unwrap();
    let other = ScriptedAdapter::with_script(|_| text("unclear"));
    let runtime = open(home.path(), |_| text(FINE));
    let registered = other.config("other", "other-model");
    runtime.shared_engine().upsert_provider(registered).unwrap();
    let mut spec = LiliaProfileSpec::default_for_mode(LiliaMode::Standard);
    spec.provider_instance_id = "other".into();
    spec.model_id = "other-model".into();
    runtime.save_custom_profile("reviewer", &spec).unwrap();
    let created = task(&runtime, "first");
    let assign = |agent: Option<&str>| {
        let task = runtime.product_store().get_task(&created.id).unwrap();
        let role = ProductRole::Review;
        let agent = agent.map(str::to_owned);
        change(&runtime, &task, TaskChange::SetRoleAgent { role, agent });
    };
    assign(Some("reviewer"));
    let executor = runtime.turn_executor();
    let run = executor.start_task_flow(&created.id, None).unwrap();
    let run = executor.execute_run(&run.id).unwrap().unwrap();
    let wait = |run: &ProductWorkflowRun| run.steps.last().unwrap().waits_for;
    assert_eq!(wait(&run), Some(StepWait::UnclearResult));

    assign(None);
    let run = decide(&runtime, &run, RunDecision::Retry);

    assert_eq!(other.requests().len(), 1);
    assert_eq!(wait(&run), Some(StepWait::Confirmation));
}

/// Another model and the agents that use it, each with the most it may do by itself.
fn other_agents(
    runtime: &LiliaHarnessRuntime,
    other: &Arc<ScriptedAdapter>,
    names: &[(&str, Option<LiliaPermissionMode>)],
) {
    let registered = other.config("other", "other-model");
    runtime.shared_engine().upsert_provider(registered).unwrap();
    let mut spec = LiliaProfileSpec::default_for_mode(LiliaMode::Standard);
    spec.provider_instance_id = "other".into();
    spec.model_id = "other-model".into();
    for (name, mode) in names {
        spec.default_permission_mode = *mode;
        runtime.save_custom_profile(name, &spec).unwrap();
    }
}

fn done_by(id: &str, name: &str) -> WorkflowStep {
    let mut step = agent(id, None);
    if let WorkflowAction::Agent(agent) = &mut step.action {
        agent.agent = Some(name.into());
    }
    step
}

#[test]
fn a_step_is_done_by_the_agent_it_chose_within_what_that_may_do() {
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    let home = tempfile::tempdir().unwrap();
    let (asked, was_asked) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel();
    let other = ScriptedAdapter::with_script(move |_| {
        asked.send(()).unwrap();
        may_go_on.recv_timeout(Duration::from_secs(60)).unwrap();
        text("made it")
    });
    let main_requests = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&main_requests);
    let runtime = open(home.path(), move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        text("made it")
    });
    runtime.set_global_lilia_permission_mode(Ask).unwrap();
    other_agents(
        &runtime,
        &other,
        &[("careful", Some(ReadOnly)), ("free", Some(Bypass))],
    );
    let steps = vec![
        agent("one", None),
        done_by("two", "careful"),
        done_by("three", "free"),
    ];
    runtime.save_automation(flow(steps)).unwrap();

    let modes = std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        scope.spawn(move || executor.run_automation_now(FLOW).unwrap());
        [(); 2].map(|()| {
            was_asked.recv_timeout(Duration::from_secs(60)).unwrap();
            let chat = conversation(&only_run(&runtime));
            let bridge = runtime.conversation_bridge();
            let mode = bridge.effective_lilia_permission_mode_for_conversation(&chat);
            go_on.send(()).unwrap();
            mode
        })
    });

    assert_eq!(modes, [ReadOnly, Ask]);
    let run = only_run(&runtime);
    assert_eq!(run.status, Status::Completed, "{run:?}");
    assert_eq!(main_requests.load(Ordering::SeqCst), 1);
    let chats: HashSet<_> = run.steps.iter().map(|step| &step.conversation_id).collect();
    assert_eq!(chats.len(), 3);
    let view = runtime.run_view(&run.id).unwrap().unwrap();
    let agents = view.steps.iter().map(|step| step.agent.as_deref());
    assert!(agents.eq([None, Some("careful"), Some("free")]));
}

#[test]
fn a_run_stops_when_the_agent_of_a_step_is_gone_until_another_is_chosen() {
    let home = tempfile::tempdir().unwrap();
    let other = ScriptedAdapter::with_script(|_| text("made it"));
    let (asked, was_asked) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel();
    let runtime = open(home.path(), move |_| {
        asked.send(()).unwrap();
        may_go_on.recv_timeout(Duration::from_secs(60)).unwrap();
        text("made it")
    });
    other_agents(&runtime, &other, &[("first", None), ("second", None)]);
    let save = |name: &str| {
        let steps = vec![agent("one", None), done_by("two", name)];
        runtime.save_automation(flow(steps)).unwrap();
    };
    save("first");

    // It is deleted while the step before it is at work.
    std::thread::scope(|scope| {
        let executor = runtime.turn_executor();
        scope.spawn(move || executor.run_automation_now(FLOW).unwrap());
        was_asked.recv_timeout(Duration::from_secs(60)).unwrap();
        lilia_harness::delete_custom_profile(runtime.paths(), "first").unwrap();
        go_on.send(()).unwrap();
    });
    let run = only_run(&runtime);
    assert_ne!(run.status, Status::Completed);
    let error = run.steps.last().unwrap().error.clone().unwrap();
    assert!(error.contains("这个代理已被删除"), "{error}");
    assert!(other.requests().is_empty());

    save("second");
    let run = decide(&runtime, &run, RunDecision::Retry);
    assert_eq!(run.status, Status::Completed, "{run:?}");
    assert_eq!(other.requests().len(), 1);

    assert!(runtime.shared_engine().remove_provider("other").unwrap());
    let refused = runtime.run_automation_now(FLOW).unwrap_err().to_string();
    assert!(
        refused.contains("第 2 步：这个代理的模型已被删除"),
        "{refused}"
    );
    let executor = runtime.turn_executor();
    let names = ["second", "first"].map(str::to_owned);
    let problems = executor.agent_problems(names);
    assert_eq!(problems["first"], AgentProblem::Deleted);
    assert_eq!(problems["second"], AgentProblem::ModelDeleted);
    assert_eq!(other.requests().len(), 1);
}

#[test]
fn a_subagent_is_called_by_the_display_name_in_its_file() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| text("made it"));
    runtime
        .save_automation(flow(vec![agent("one", None)]))
        .unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let agents = home.path().join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    let file = "---\nname: Reviewer\ndisplay-name: 代码审查\n---\nReview it.";
    std::fs::write(agents.join("reviewer.md"), file).unwrap();
    let labels = runtime.subagent_labels(&conversation(&only_run(&runtime)));
    assert_eq!(labels["reviewer"], "代码审查");
}

#[test]
fn a_retry_with_another_agent_does_no_more_than_the_step_may_now() {
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    for (global, own, now, is_for_tasks_now) in [
        (Bypass, None, Some(ReadOnly), false),
        (Bypass, Some(ReadOnly), None, false),
        (Ask, None, None, false),
        (Bypass, None, Some(ReadOnly), true),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut asked = 0;
        let other = ScriptedAdapter::with_script(move |_| {
            asked += 1;
            match asked {
                1 => model_error(),
                2 => touch(),
                _ => text("made it"),
            }
        });
        let runtime = open(home.path(), |_| touch());
        other_agents(&runtime, &other, &[("first", None), ("second", own)]);
        runtime.set_global_lilia_permission_mode(global).unwrap();
        let mut step = done_by("one", "first");
        if let WorkflowAction::Agent(agent) = &mut step.action {
            agent.permission_mode = Some(Bypass.as_str().into());
        }
        let mut input = flow(vec![step]);
        runtime.save_automation(input.clone()).unwrap();
        runtime.run_automation_now(FLOW).unwrap();
        let run = only_run(&runtime);
        assert_eq!(run.status, Status::Failed);

        let mut step = agent("one", now);
        if is_for_tasks_now {
            input.on_event = Some(TaskEvent::Done);
        } else if let WorkflowAction::Agent(agent) = &mut step.action {
            agent.agent = Some("second".into());
        }
        input.steps = vec![step];
        runtime.save_automation(input).unwrap();
        let run = decide(&runtime, &run, RunDecision::Retry);

        if global == Ask {
            assert_eq!(run.steps[1].waits_for, Some(StepWait::Answer), "{run:?}");
        } else {
            assert_eq!(run.status, Status::Completed, "{run:?}");
            assert_eq!(other.requests().len(), 3);
        }
        let agent = if is_for_tasks_now { "first" } else { "second" };
        assert_eq!(run.step_agents["one"], agent);
        let made = home.path().join("workspace/made.txt").exists();
        assert_eq!(
            made, is_for_tasks_now,
            "the run keeps the mode with its agent"
        );
    }
}

#[test]
fn nobody_takes_the_place_of_an_agent_that_is_gone_while_its_request_waits() {
    for (is_role, loses_model) in [(false, false), (false, true), (true, false)] {
        let home = tempfile::tempdir().unwrap();
        let other = ScriptedAdapter::with_script(|_| touch());
        let main = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&main);
        let mut runtime = open(home.path(), move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            text("made it")
        });
        other_agents(&runtime, &other, &[("first", None)]);
        if is_role {
            let created = task(&runtime, "one");
            let role = ProductRole::Implement;
            let agent = Some("first".into());
            change(&runtime, &created, TaskChange::SetRoleAgent { role, agent });
            let executor = runtime.turn_executor();
            let run = executor.start_task_flow(&created.id, None).unwrap();
            executor.execute_run(&run.id).unwrap();
        } else {
            let steps = vec![done_by("one", "first"), agent("two", None)];
            runtime.save_automation(flow(steps)).unwrap();
            runtime.run_automation_now(FLOW).unwrap();
        }
        let run = only_run(&runtime);
        assert_eq!(run.steps[0].waits_for, Some(StepWait::Answer), "{run:?}");

        let problem = if loses_model {
            assert!(runtime.shared_engine().remove_provider("other").unwrap());
            AgentProblem::ModelDeleted
        } else {
            assert!(runtime.delete_custom_profile("first").unwrap());
            AgentProblem::Deleted
        };
        let chat = conversation(&run);
        let pending = runtime.conversation_pending_approvals(&chat).unwrap();
        let turn = pending[0].request.turn_id.clone();
        let yes = pending[0].decision(PermissionDecisionKind::Approved);
        let refused = runtime.submit_conversation_approval(&chat, &turn, vec![yes]);
        assert!(refused.is_err());

        let run =
            eventually(|| Some(only_run(&runtime)).filter(|run| run.status != Status::Waiting));
        assert_eq!(run.status, Status::Failed);
        assert_eq!(run.steps.len(), 1);
        assert_eq!(run.steps[0].error.as_deref(), Some(problem.user_message()));
        assert!(!home.path().join("workspace/made.txt").exists());
        assert_eq!(other.requests().len(), 1);
        assert_eq!(main.load(Ordering::SeqCst), 0);
        let pending = runtime.conversation_pending_approvals(&chat).unwrap();
        assert!(pending.is_empty());
    }
}

#[test]
fn an_automation_for_a_task_leaves_the_agents_to_the_roles() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| text("made it"));
    let mut input = flow(vec![done_by("one", "anyone")]);
    input.on_event = Some(TaskEvent::Done);
    assert!(runtime.save_automation(input.clone()).is_err());
    input.on_event = None;
    runtime.save_automation(input).unwrap();
}

#[test]
fn the_built_in_flow_has_a_limit_unless_the_user_took_it_away() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| text("made it"));
    assert_eq!(runtime.flow_cost_limit_cents(), Some(1_000));
    let settings = home.path().join("flow_settings.json");
    for limit in [Some(250), None] {
        runtime.set_flow_cost_limit_cents(limit).unwrap();
        assert_eq!(runtime.flow_cost_limit_cents(), limit);
    }
    let too_much = r#"{"cost_limit_cents":18446744073709551615}"#;
    for damaged in ["{damaged", r#"{"cost_limit_cents":0}"#, too_much] {
        std::fs::write(&settings, damaged).unwrap();
        assert_eq!(runtime.flow_cost_limit_cents(), Some(1_000));
    }
}

#[test]
fn a_finished_task_starts_the_automations_that_wait_for_it_once() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), |_| text("made it"));
    let mut waits = flow(vec![agent("one", None), agent("two", None)]);
    waits.on_event = Some(TaskEvent::Done);
    let earlier = task(&runtime, "earlier");
    let done = || TaskChange::SetStatus {
        status: ProductTaskStatus::Done,
        blocked_reason: None,
    };
    change(&runtime, &earlier, done());
    runtime.save_automation(waits).unwrap();
    assert_eq!(support::run_due(&runtime), []);
    let now = 1_000;
    let service = runtime.automation_service();
    assert_eq!(service.next_due_at(now).unwrap(), None);
    let finished = task(&runtime, "finished");
    change(&runtime, &finished, done());
    assert_eq!(service.next_due_at(now).unwrap(), Some(now));

    support::run_due(&runtime);
    while service.next_due_at(now).unwrap() == Some(now) {
        support::run_due(&runtime);
    }

    let run = only_run(&runtime);
    assert_eq!(
        (run.status, run.task_id),
        (Status::Completed, Some(finished.id))
    );
    let hidden = runtime.product_store().list_conversations().unwrap();
    let of_run = |id: &WorkflowRunId| {
        let of_run = |chat: &&lilia_contracts::ProductConversation| {
            chat.workflow_run_id.as_ref() == Some(id)
        };
        hidden.iter().filter(of_run).count()
    };
    assert_eq!(of_run(&run.id), 2);
    let by_status = runtime.project_automations(&project(&runtime)).unwrap();
    let steps: BTreeMap<_, _> = by_status
        .automations
        .iter()
        .map(|one| (one.spec.id.as_str(), one.steps))
        .collect();
    assert_eq!(steps, BTreeMap::from([(FLOW, 2)]));
    assert!(by_status.active.is_empty());
}

const RETRY_AFTER_SECS: u32 = 3_600;

/// Tries a step again twice by itself, an hour after each failure.
fn retried(mut step: WorkflowStep) -> WorkflowStep {
    if let WorkflowAction::Agent(agent) = &mut step.action {
        agent.retry = Some(StepRetry {
            times: 2,
            after_secs: RETRY_AFTER_SECS,
        });
    }
    step
}

fn model_is_down(message: &str) -> Reply {
    Err(ProtocolError {
        code: "agent.adapter.http_status".into(),
        class: ProtocolErrorClass::NonRetryable,
        message: format!("{message} - retry in 100ms"),
        retry_after_ms: Some(1),
    })
}

/// Does what is due when the next attempt is, and waits until that ended or waits.
fn run_due_after_the_interval(runtime: &LiliaHarnessRuntime) {
    let due = only_run(runtime).steps.last().unwrap().due_at.unwrap() as u64;
    run_due_at(runtime, due);
}

fn run_due_at(runtime: &LiliaHarnessRuntime, due: u64) {
    let service = runtime.automation_service();
    let (report, reports) = std::sync::mpsc::channel();
    let executor = runtime.turn_executor();
    service.start_due_automations(due, &executor, move |ended| {
        let _ = report.send(ended);
    });
    assert!(reports.iter().all(|ended| ended.is_ok()));
}

fn has_tool_result(request: &ModelGenerateRequest) -> bool {
    let mut messages = request.request.messages.iter();
    messages.any(|message| message.role == AgentRole::Tool)
}

#[test]
fn a_step_that_only_read_is_tried_again_once_the_model_can_be_back() {
    let home = tempfile::tempdir().unwrap();
    let mut asked = 0;
    let runtime = open(home.path(), move |request| {
        if has_tool_result(request) {
            return model_is_down("http 500 internal server error");
        }
        asked += 1;
        tool_call(
            &format!("list-{asked}"),
            "workspace.list_dir",
            json!({ "path": "." }),
        )
    });
    let steps = vec![retried(agent("one", None)), agent("two", None)];
    runtime.save_automation(flow(steps)).unwrap();
    runtime.run_automation_now(FLOW).unwrap();

    let run = only_run(&runtime);
    let expected = [("one", Status::Failed), ("one", Status::Waiting)];
    assert_eq!(attempts(&run), expected, "{run:?}");
    assert_eq!(run.steps[1].waits_for, Some(StepWait::Retry));
    let due = run.steps[1].due_at.unwrap() - run.steps[0].finished_at.unwrap();
    assert!((0..10_000).contains(&(due - i64::from(RETRY_AFTER_SECS) * 1_000)));
    assert_eq!(support::run_due(&runtime), [], "it is not due yet");
    assert_eq!(needs_user(&runtime), []);
    let view = runtime.run_view(&run.id).unwrap().unwrap();
    let planned = view.steps[0].attempt.clone().unwrap().planned_retry;
    let planned = planned.unwrap();
    assert_eq!(planned.failure, run.steps[0].error);
    assert_eq!(planned.more, 1);

    // It becomes due while the program is closed.
    drop(runtime);
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&requests);
    let runtime = open(home.path(), move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        text("made it")
    });
    assert_eq!(attempts(&only_run(&runtime)), expected);
    let due = run.steps[1].due_at.unwrap() as u64;
    let service = runtime.automation_service();
    assert_eq!(service.next_due_at(due).unwrap(), Some(due));
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| run_due_at(&runtime, due));
        }
    });
    let run = eventually(|| Some(only_run(&runtime)).filter(|run| run.status != Status::Running));
    assert_eq!(run.status, Status::Completed, "{run:?}");
    let expected = [
        ("one", Status::Failed),
        ("one", Status::Completed),
        ("two", Status::Completed),
    ];
    assert_eq!(attempts(&run), expected);
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

#[test]
fn a_step_that_may_have_changed_something_is_left_to_the_user() {
    let written = json!({ "path": "made.txt", "content": "made" });
    let remembered = json!({ "title": "one", "content": "made" });
    let started = json!({ "program": "no-such-program", "args": [] });
    for (tool, input) in [
        ("workspace.write_file", written),
        ("terminal.exec", started),
        ("memory.save", remembered),
    ] {
        let home = tempfile::tempdir().unwrap();
        let runtime = open(home.path(), move |request| {
            if has_tool_result(request) {
                return model_is_down("http 503 service unavailable");
            }
            tool_call("call", tool, input.clone())
        });
        let step = agent("one", Some(LiliaPermissionMode::Bypass));
        runtime.save_automation(flow(vec![retried(step)])).unwrap();
        runtime.run_automation_now(FLOW).unwrap();
        let run = only_run(&runtime);
        assert_eq!(attempts(&run), [("one", Status::Failed)], "{tool}");
        assert_eq!(run.status, Status::Failed);
        // Not for another reason than the model.
        assert_eq!(
            run.steps[0].error.as_deref(),
            Some("模型请求失败。"),
            "{tool}: {run:?}"
        );
    }
}

#[test]
fn what_a_step_did_before_its_turn_began_anew_counts() {
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::clone(&requests);
    let runtime = open(home.path(), move |request| {
        let mut asked = asked.lock().unwrap();
        asked.push(has_tool_result(request));
        match asked.len() {
            1 => tool_call("call", "subagent.list", json!({})),
            _ => model_is_down("http 503 service unavailable"),
        }
    });
    let step = agent("one", Some(LiliaPermissionMode::Bypass));
    runtime.save_automation(flow(vec![retried(step)])).unwrap();
    runtime.run_automation_now(FLOW).unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(requests[..3], [false, true, false], "its turn began anew");
    assert_eq!(attempts(&only_run(&runtime)), [("one", Status::Failed)]);
}

#[cfg(unix)]
#[test]
fn a_step_during_which_a_hook_ran_is_left_to_the_user() {
    let failed = ("one", Status::Failed);
    let planned = ("one", Status::Waiting);
    for (event, expected) in [
        ("SessionStart", vec![failed]),
        ("UserPromptSubmit", vec![failed]),
        ("PostToolUse", vec![failed]),
        ("Notification", vec![failed, planned]),
        ("TurnEnd", vec![failed, planned]),
    ] {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let log = home.path().join("ran");
        let script = format!("echo ran >> {}", log.display());
        let hook = json!({ "id": "own", "event": event, "command": "sh", "args": ["-c", script] });
        let hooks = json!({ "hooks": [hook] }).to_string();
        std::fs::write(config.join("hooks.json"), hooks).unwrap();
        let runtime = open(home.path(), |request| {
            if has_tool_result(request) {
                return model_is_down("http 503 service unavailable");
            }
            tool_call("call", "workspace.list_dir", json!({ "path": "." }))
        });
        let steps = vec![retried(agent("one", None))];
        runtime.save_automation(flow(steps)).unwrap();
        runtime.run_automation_now(FLOW).unwrap();
        assert_eq!(attempts(&only_run(&runtime)), expected, "{event}");
        assert!(log.exists(), "{event}");
    }
}

#[test]
fn a_failure_that_does_not_go_away_by_itself_is_not_tried_again() {
    for message in [
        "http 401 unauthorized",
        "http 400 invalid_request_error",
        "http 429 insufficient_quota: you exceeded your current quota",
    ] {
        let home = tempfile::tempdir().unwrap();
        let runtime = open(home.path(), move |_| model_is_down(message));
        let steps = vec![retried(agent("one", None))];
        runtime.save_automation(flow(steps)).unwrap();
        runtime.run_automation_now(FLOW).unwrap();
        let run = only_run(&runtime);
        assert_eq!(attempts(&run), [("one", Status::Failed)], "{message}");
    }
}

#[test]
fn another_try_by_itself_may_do_no_more_than_the_one_before() {
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    for is_lowered in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let is_down = Arc::new(AtomicBool::new(true));
        let down = Arc::clone(&is_down);
        let other = ScriptedAdapter::with_script(move |request| {
            if down.load(Ordering::SeqCst) {
                model_is_down("http 503 service unavailable")
            } else if has_tool_result(request) {
                text("made it")
            } else {
                touch()
            }
        });
        let runtime = open(home.path(), |_| text("made it"));
        runtime.set_global_lilia_permission_mode(Bypass).unwrap();
        let mode = if is_lowered { Bypass } else { Ask };
        other_agents(&runtime, &other, &[("first", Some(mode))]);
        let steps = vec![retried(done_by("one", "first"))];
        runtime.save_automation(flow(steps)).unwrap();
        runtime.run_automation_now(FLOW).unwrap();
        let run = only_run(&runtime);
        assert_eq!(run.steps[1].waits_for, Some(StepWait::Retry), "{run:?}");

        if is_lowered {
            let set = |mode| {
                let chat = conversation(&run);
                let set = runtime.set_conversation_lilia_permission_mode(&chat, mode);
                set.unwrap();
            };
            set(ReadOnly);
            set(Bypass);
        } else {
            other_agents(&runtime, &other, &[("first", Some(Bypass))]);
        }
        is_down.store(false, Ordering::SeqCst);
        run_due_after_the_interval(&runtime);

        let run = only_run(&runtime);
        let asks = run.steps[1].waits_for == Some(StepWait::Answer);
        assert_eq!(asks, !is_lowered, "{run:?}");
        assert_eq!(run.steps.len(), 2);
        assert!(!home.path().join("workspace/made.txt").exists());
    }
}

#[test]
fn a_planned_attempt_is_begun_or_given_up_by_the_user() {
    let home = tempfile::tempdir().unwrap();
    let is_down = Arc::new(AtomicBool::new(true));
    let down = Arc::clone(&is_down);
    let runtime = open(home.path(), move |_| match down.load(Ordering::SeqCst) {
        true => model_is_down("http 503 service unavailable"),
        false => text("made it"),
    });
    let steps = vec![retried(agent("one", None)), agent("two", None)];
    runtime.save_automation(flow(steps)).unwrap();
    runtime.run_automation_now(FLOW).unwrap();

    let waiting = only_run(&runtime);
    let run = decide(&runtime, &waiting, RunDecision::Retry);
    let failed = ("one", Status::Failed);
    let expected = [failed, failed, ("one", Status::Waiting)];
    assert_eq!(attempts(&run), expected);
    let run = decide(&runtime, &run, RunDecision::StopRetrying);
    assert_eq!(attempts(&run), [failed, failed]);
    let id = run.id.clone();
    let failure = matches!(
        needs_user(&runtime).as_slice(),
        [(AttentionSubject::Run(run), AttentionReason::Failed(_))] if *run == id
    );
    assert!(failure, "{:?}", needs_user(&runtime));

    is_down.store(false, Ordering::SeqCst);
    let run = decide(&runtime, &run, RunDecision::Retry);
    assert_eq!(run.status, Status::Completed, "{run:?}");
}
