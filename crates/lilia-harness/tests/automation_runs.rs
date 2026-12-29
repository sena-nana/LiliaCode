#![cfg(unix)]

//! Automations whose process is killed. The process is a copy of this test program that runs one
//! automation and dies at a given moment.

mod support;

use std::io::Write as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use lilia_contracts::{
    AgentStep, ConversationId, LocalDate, ProductWorkflowRun, ProductWorkflowRunStatus, ProjectId,
    WorkflowAction, WorkflowDefinition, WorkflowId, WorkflowRunId, WorkflowStep, WorkflowStepRun,
};
use lilia_harness::{
    AutomationRunRecord, AutomationService, ConversationRunState, HookEvent, HookRule, HookScope,
    LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode, SaveAutomationInput,
};
use lilia_product::{AttentionReason, AttentionSubject};
use lilia_storage::{HomeWriter, HomeWriterError, LiliaDataPaths, SqliteProductStore, WriterRole};
use mutsuki_agent_contracts::{ProtocolError, ProtocolErrorClass};
use serde_json::json;
use support::{FailingLogs, Reply, ScriptedAdapter, text, tool_call};

const HOME: &str = "LILIA_TEST_AUTOMATION_HOME";
const DIES: &str = "LILIA_TEST_AUTOMATION_DIES";
const AUTOMATION: &str = "nightly";

fn open(home: &Path, mut script: impl FnMut() -> Reply + Send + 'static) -> LiliaHarnessRuntime {
    let requests = home.join("requests");
    let adapter = ScriptedAdapter::with_script(move |_| {
        let mut file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(&requests)
            .unwrap();
        writeln!(file, "request").unwrap();
        script()
    });
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Standard,
        LiliaHarnessOptions {
            workspace_root: Some(workspace),
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn requests(home: &Path) -> usize {
    std::fs::read_to_string(home.join("requests")).map_or(0, |text| text.lines().count())
}

fn automation(prompt: &str) -> SaveAutomationInput {
    SaveAutomationInput {
        id: Some(AUTOMATION.into()),
        name: "Nightly".into(),
        prompt: prompt.into(),
        interval_secs: 3_600,
        permission_mode: Some(LiliaPermissionMode::Ask),
        enabled: true,
        ..Default::default()
    }
}

#[test]
#[ignore = "the process that the tests below kill"]
fn run_one_automation() {
    let Some(home) = std::env::var_os(HOME) else {
        return;
    };
    let home = Path::new(&home).to_owned();
    let dies = std::env::var(DIES).unwrap();
    let hook = match dies.as_str() {
        "before the turn" => Some(HookEvent::UserPromptSubmit),
        "after the turn" | "after the second try" => Some(HookEvent::TurnEnd),
        "after asking" => Some(HookEvent::Notification),
        _ => None,
    };
    let touch = || {
        tool_call(
            "touch",
            "terminal.exec",
            json!({ "program": "touch", "args": ["made.txt"] }),
        )
    };
    let mut asked = false;
    let runtime = open(&home, {
        let home = home.clone();
        move || match dies.as_str() {
            "during the turn" if asked => std::process::abort(),
            "during the turn" => {
                asked = true;
                tool_call("list", "workspace.list_dir", json!({ "path": "." }))
            }
            "after asking" => touch(),
            "when told to" => {
                std::fs::write(home.join("started"), "").unwrap();
                std::thread::sleep(Duration::from_secs(120));
                text("never")
            }
            "after the second try" if !asked => {
                asked = true;
                Err(ProtocolError {
                    code: "agent.adapter.http_status".into(),
                    class: ProtocolErrorClass::RateLimited,
                    message: "http 503 service unavailable".into(),
                    retry_after_ms: None,
                })
            }
            _ => text("all good"),
        }
    });
    if let Some(event) = hook {
        runtime
            .window_settings()
            .upsert_hook(
                HookScope::Global,
                HookRule {
                    id: "kill".into(),
                    event,
                    command: "sh".into(),
                    args: vec!["-c".into(), "kill -9 $PPID".into()],
                    enabled: true,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    runtime.save_automation(automation("go")).unwrap();
    support::run_due(&runtime);
}

fn start(home: &Path, dies: &str) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "run_one_automation", "--ignored", "--nocapture"])
        .env(HOME, home)
        .env(DIES, dies)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Opens the home of an automation whose process died, without the hook that killed it.
fn reopen_after(home: &Path, dies: &str) -> LiliaHarnessRuntime {
    let status = start(home, dies).wait().unwrap();
    assert_eq!(status.code(), None, "the process ended by itself");
    let runtime = open(home, || panic!("nothing may run"));
    let settings = runtime.window_settings();
    settings.remove_hook(HookScope::Global, "kill").unwrap();
    runtime
}

fn only_run(runtime: &LiliaHarnessRuntime) -> AutomationRunRecord {
    let mut runs = runtime.list_automation_runs(Some(AUTOMATION)).unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(
        support::run_due(runtime).is_empty(),
        "the automation runs again by itself"
    );
    assert_eq!(runtime.list_automation_runs(None).unwrap(), runs);
    runs.remove(0)
}

fn conversation(run: &AutomationRunRecord) -> ConversationId {
    ConversationId::new(run.conversation_id.clone().unwrap()).unwrap()
}

fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_millis() as i64
}

/// Leaves the automation as if it was about to send its prompt.
fn record_start(runtime: &LiliaHarnessRuntime, id: &str, chat: &ConversationId, at: i64) {
    let step = WorkflowStep {
        id: "agent".into(),
        name: String::new(),
        action: WorkflowAction::Agent(AgentStep {
            prompt: "go".into(),
            ..AgentStep::default()
        }),
    };
    let attempt = WorkflowStepRun {
        step_id: "agent".into(),
        attempt: 1,
        status: ProductWorkflowRunStatus::Running,
        waits_for: None,
        due_at: None,
        conversation_id: Some(chat.clone()),
        agent_session: None,
        turn_id: Some("turn-wanted".into()),
        at_most_mode: None,
        started_at: at,
        finished_at: None,
        summary: String::new(),
        error: None,
        problems: None,
        comment: None,
        goes_to: None,
        cost_before: None,
        cost: None,
    };
    let run = ProductWorkflowRun {
        id: WorkflowRunId::new(format!("run-{id}")).unwrap(),
        workflow_id: WorkflowId::new(id).unwrap(),
        workflow_version: 1,
        name: "Nightly".into(),
        status: ProductWorkflowRunStatus::Running,
        project_id: None,
        task_id: None,
        permission_mode: None,
        cost_limit_cents: None,
        agents: Default::default(),
        step_agents: Default::default(),
        chain_depth: 0,
        steps: vec![attempt],
    };
    let definition = WorkflowDefinition { steps: vec![step] };
    let store = runtime.product_store();
    store
        .transact(|tx| tx.insert_workflow_run(&run, &definition))
        .unwrap();
}

fn sql(home: &Path, statements: &str) {
    let db = rusqlite::Connection::open(LiliaDataPaths::from_home(home).product_db()).unwrap();
    db.execute_batch(statements).unwrap();
}

/// What the overview of the project says about interrupted work.
fn interrupted(runtime: &LiliaHarnessRuntime) -> Vec<AttentionSubject> {
    interrupted_in(runtime, &runtime.list_projects().unwrap()[0].id)
}

fn interrupted_in(runtime: &LiliaHarnessRuntime, project: &ProjectId) -> Vec<AttentionSubject> {
    let today = LocalDate::new(2026, 12, 24).unwrap();
    let overview = runtime.project_overview(project, today, Vec::new());
    let mut attention = overview.unwrap().attention;
    attention.retain(|item| item.reason == AttentionReason::Interrupted);
    attention.into_iter().map(|item| item.subject).collect()
}

#[test]
fn a_run_killed_before_its_turn_is_interrupted_and_not_repeated() {
    let home = tempfile::tempdir().unwrap();
    let runtime = reopen_after(home.path(), "before the turn");

    let run = only_run(&runtime);

    assert_eq!(run.status, ProductWorkflowRunStatus::Interrupted);
    assert!(run.error.is_some_and(|error| !error.is_empty()));
    assert_eq!(requests(home.path()), 0);
    let subject = AttentionSubject::Run(WorkflowRunId::new(run.run_id).unwrap());
    assert_eq!(interrupted(&runtime), [subject]);

    drop(runtime);
    let runtime = open(home.path(), || panic!("nothing may run"));
    assert!(
        interrupted(&runtime).is_empty(),
        "only what the last exit did"
    );
}

#[test]
fn a_run_killed_before_its_turn_is_news_in_its_project_until_the_user_looks() {
    let home = tempfile::tempdir().unwrap();
    let runtime = reopen_after(home.path(), "before the turn");
    let chat = conversation(&only_run(&runtime));
    let own = runtime.product_store().get_conversation(&chat).unwrap();
    let other = runtime.create_project("other", None).unwrap().id;
    let count = |project| interrupted_in(&runtime, project).len();
    assert_eq!((count(&own.project_id), count(&other)), (1, 0));

    assert!(runtime.mark_failure_seen(&chat).unwrap());

    assert_eq!(count(&own.project_id), 0);
    assert!(!runtime.mark_failure_seen(&chat).unwrap());
}

#[test]
fn looking_at_an_interrupted_run_takes_it_and_its_conversation_from_the_overview() {
    let home = tempfile::tempdir().unwrap();
    let runtime = reopen_after(home.path(), "during the turn");
    let run = WorkflowRunId::new(only_run(&runtime).run_id).unwrap();
    let project = runtime.list_projects().unwrap()[0].id.clone();
    let shown = || {
        let today = LocalDate::new(2026, 12, 24).unwrap();
        let overview = runtime.project_overview(&project, today, Vec::new());
        overview.unwrap().attention.len()
    };
    assert_eq!(shown(), 1);

    assert!(runtime.mark_run_seen(&run).unwrap());

    assert_eq!(shown(), 0);
    assert!(!runtime.mark_run_seen(&run).unwrap());
}

#[test]
fn a_run_killed_during_its_turn_is_interrupted_and_the_user_can_run_it_again() {
    let home = tempfile::tempdir().unwrap();
    let runtime = reopen_after(home.path(), "during the turn");

    let run = only_run(&runtime);

    assert_eq!(run.status, ProductWorkflowRunStatus::Interrupted);
    assert_eq!(run.finished_at_ms, None);
    assert_eq!(requests(home.path()), 2);
    let interrupted = runtime.list_interrupted_conversations().unwrap();
    assert_eq!(interrupted[0].id, conversation(&run));
    let subject = AttentionSubject::Run(WorkflowRunId::new(run.run_id.as_str()).unwrap());
    assert_eq!(self::interrupted(&runtime), [subject]);
    let planned = runtime.get_automation(AUTOMATION).unwrap().unwrap();
    assert_eq!(planned.last_run_at_ms, Some(run.started_at_ms));
    // Planned when the run started, a moment before its turn.
    let next = planned.next_run_at_ms.unwrap();
    assert!((run.started_at_ms + 3_600_000).abs_diff(next) < 1_000);

    drop(runtime);
    let runtime = open(home.path(), || text("second try"));
    assert_eq!(only_run(&runtime), run, "opening again changes nothing");
    let again = runtime.run_automation_now(AUTOMATION).unwrap();
    assert_eq!(again.summary, "second try");
    assert_eq!(again.conversation_id, run.conversation_id);
    let runs = runtime.list_automation_runs(None).unwrap();
    assert_eq!(runs, [again, run]);
}

#[test]
fn a_run_killed_after_its_turn_gets_the_result_from_the_conversation() {
    let home = tempfile::tempdir().unwrap();
    let runtime = reopen_after(home.path(), "after the turn");

    let run = only_run(&runtime);

    assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
    assert_eq!((run.summary.as_str(), &run.error), ("all good", &None));
    assert!(run.finished_at_ms.unwrap() >= run.started_at_ms);
    assert_eq!(requests(home.path()), 1);
    let planned = runtime.get_automation(AUTOMATION).unwrap().unwrap();
    assert_eq!(planned.last_run_at_ms, run.finished_at_ms);
}

/// An automation of an older version that was at work when the program ended, and whose conversation
/// `damage` changed meanwhile.
fn run_after(home: &Path, damage: &str) -> AutomationRunRecord {
    let runtime = open(home, || text("answer"));
    let chat = runtime.create_conversation(None, "chat").unwrap().id;
    let mut input = automation("go");
    input.conversation_id = Some(chat.as_str().to_owned());
    runtime.save_automation(input).unwrap();
    runtime.run_conversation_prompt(&chat, "earlier").unwrap();
    record_start(&runtime, AUTOMATION, &chat, now_ms());
    drop(runtime);
    let logs = home.join("agent/sessions.sqlite3");
    let attach = format!("ATTACH '{}' AS logs;", logs.display());
    let of_older_version = "UPDATE workflow_steps SET turn_id = NULL;";
    sql(home, &format!("{attach} {of_older_version} {damage}"));
    only_run(&open(home, || panic!("nothing may run")))
}

#[test]
fn a_run_whose_conversation_cannot_be_read_says_so_and_is_not_repeated() {
    let log = "UPDATE logs.agent_sessions SET payload_json = '{';";
    let binding = "UPDATE agent_session_bindings SET agent_session = '';";
    for damage in [log, binding] {
        let home = tempfile::tempdir().unwrap();
        let run = run_after(home.path(), damage);
        assert_eq!(run.status, ProductWorkflowRunStatus::Failed, "{damage}");
        assert!(run.error.is_some_and(|error| !error.is_empty()));
    }
}

#[test]
fn a_run_whose_log_is_gone_is_interrupted_and_not_repeated() {
    let home = tempfile::tempdir().unwrap();
    let run = run_after(home.path(), "DELETE FROM logs.agent_sessions;");
    assert_eq!(run.status, ProductWorkflowRunStatus::Interrupted);
}

#[test]
fn a_run_killed_after_asking_still_waits_for_the_answer() {
    let home = tempfile::tempdir().unwrap();
    let runtime = reopen_after(home.path(), "after asking");

    let run = only_run(&runtime);

    assert_eq!(run.status, ProductWorkflowRunStatus::Waiting);
    let conversation = conversation(&run);
    assert_eq!(
        runtime.run_states().state(&conversation),
        ConversationRunState::WaitingUser
    );
    assert_eq!(
        runtime
            .conversation_pending_approvals(&conversation)
            .unwrap()
            .len(),
        1
    );
    assert!(!home.path().join("workspace/made.txt").exists());
}

/// The run of an automation whose process died and whose log the database did not give when the
/// program started. It gives it now, and the user opened the conversation or the program again.
fn run_missed_at_first(
    home: &Path,
    dies: &str,
    starts_again: bool,
) -> (LiliaHarnessRuntime, AutomationRunRecord) {
    let status = start(home, dies).wait().unwrap();
    assert_eq!(status.code(), None, "the process ended by itself");
    let failing = FailingLogs::new(home, "next_event_sequence", "TRUE");
    let mut runtime = open(home, || panic!("nothing may run"));
    let settings = runtime.window_settings();
    settings.remove_hook(HookScope::Global, "kill").unwrap();
    let run = only_run(&runtime);
    assert_eq!(run.status, ProductWorkflowRunStatus::Running);
    let chat = conversation(&run);
    runtime.conversation_messages(&chat).unwrap_err();
    if starts_again {
        drop((runtime, failing));
        runtime = open(home, || panic!("nothing may run"));
    } else {
        drop(failing);
        runtime.conversation_messages(&chat).unwrap();
    }
    let mut runs = runtime.list_automation_runs(None).unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    (runtime, runs.remove(0))
}

#[test]
fn a_completed_run_gets_its_result_once_the_database_gives_its_log() {
    for starts_again in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (_runtime, run) = run_missed_at_first(home.path(), "after the turn", starts_again);

        assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
        assert_eq!((run.summary.as_str(), &run.error), ("all good", &None));
    }
}

#[test]
fn a_run_that_was_cut_off_is_interrupted_once_the_database_gives_its_log() {
    for starts_again in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (runtime, run) = run_missed_at_first(home.path(), "during the turn", starts_again);

        assert_eq!(run.status, ProductWorkflowRunStatus::Interrupted);
        let subject = AttentionSubject::Run(WorkflowRunId::new(run.run_id).unwrap());
        assert_eq!(interrupted(&runtime), [subject]);
    }
}

#[test]
fn a_question_of_a_run_is_kept_until_the_database_gives_its_log() {
    for starts_again in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (runtime, run) = run_missed_at_first(home.path(), "after asking", starts_again);

        assert_eq!(run.status, ProductWorkflowRunStatus::Waiting);
        let chat = conversation(&run);
        let asked = runtime.conversation_pending_approvals(&chat).unwrap();
        assert_eq!(asked.len(), 1);
    }
}

#[test]
fn an_earlier_turn_of_the_conversation_is_not_taken_for_the_result() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), || text("an earlier answer"));
    let chat = runtime.create_conversation(None, "chat").unwrap().id;
    runtime.run_conversation_prompt(&chat, "hello").unwrap();
    let mut input = automation("go");
    input.conversation_id = Some(chat.as_str().to_owned());
    runtime.save_automation(input).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    record_start(&runtime, AUTOMATION, &chat, now_ms());
    drop(runtime);

    let runtime = open(home.path(), || panic!("nothing may run"));

    assert_eq!(
        only_run(&runtime).status,
        ProductWorkflowRunStatus::Interrupted
    );
}

#[test]
fn a_turn_of_the_user_is_not_taken_for_the_result() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), || text("answer to the user"));
    let chat = runtime.create_conversation(None, "chat").unwrap().id;
    let mut input = automation("go");
    input.conversation_id = Some(chat.as_str().to_owned());
    runtime.save_automation(input).unwrap();
    record_start(&runtime, AUTOMATION, &chat, now_ms());
    runtime.run_conversation_prompt(&chat, "mine").unwrap();
    drop(runtime);

    let runtime = open(home.path(), || text("answer to the automation"));

    let cut_off = only_run(&runtime);
    assert_eq!(cut_off.status, ProductWorkflowRunStatus::Interrupted);

    let sabotage = "CREATE TRIGGER full_disk BEFORE UPDATE OF status ON workflow_steps
                    WHEN old.status = 'running' BEGIN SELECT RAISE(ABORT, 'disk full'); END;";
    sql(home.path(), sabotage);
    runtime.run_automation_now(AUTOMATION).unwrap();
    runtime
        .run_conversation_prompt(&chat, "mine again")
        .unwrap();
    drop(runtime);
    sql(home.path(), "DROP TRIGGER full_disk;");
    // The clock was set back meanwhile.
    sql(
        home.path(),
        "UPDATE workflow_steps SET started_at = started_at + 3600000 WHERE status = 'running';",
    );

    let runtime = open(home.path(), || panic!("nothing may run"));

    let run = runtime.list_automation_runs(None).unwrap().remove(0);
    assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
    assert_eq!(run.summary, "answer to the automation");
}

#[test]
fn the_result_of_a_repeated_turn_is_found() {
    let home = tempfile::tempdir().unwrap();
    let runtime = reopen_after(home.path(), "after the second try");

    let run = only_run(&runtime);

    assert_eq!(requests(home.path()), 2);
    assert_eq!(run.status, ProductWorkflowRunStatus::Completed);
    assert_eq!(run.summary, "all good");
}

#[test]
fn one_broken_automation_does_not_leave_the_other_runs_running() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), || panic!("nothing may run"));
    let chat = runtime.create_conversation(None, "chat").unwrap().id;
    for id in ["first", "second", "third"] {
        let mut input = automation("go");
        input.id = Some(id.into());
        runtime.save_automation(input).unwrap();
        record_start(&runtime, id, &chat, now_ms());
    }
    drop(runtime);
    sql(
        home.path(),
        "UPDATE product_entities SET payload_json = 'no json'
         WHERE kind = 'workflow' AND id = 'first';",
    );

    let runtime = open(home.path(), || panic!("nothing may run"));

    let runs = runtime.product_store().list_workflow_runs(None).unwrap();
    assert_eq!(runs.len(), 3);
    for run in runs {
        assert_eq!(run.status, ProductWorkflowRunStatus::Interrupted);
        assert_eq!(run.steps[0].status, ProductWorkflowRunStatus::Interrupted);
    }
}

/// A home as the upgrade leaves it: when the run started is not known, only when it was due.
fn upgraded(home: &Path, meanwhile: Option<&str>) -> LiliaHarnessRuntime {
    let runtime = open(home, || text("answer"));
    let chat = runtime.create_conversation(None, "chat").unwrap().id;
    let mut input = automation("go");
    input.conversation_id = Some(chat.as_str().to_owned());
    runtime.save_automation(input).unwrap();
    runtime.run_conversation_prompt(&chat, "earlier").unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let due = now_ms();
    record_start(&runtime, AUTOMATION, &chat, due);
    if let Some(prompt) = meanwhile {
        runtime.run_conversation_prompt(&chat, prompt).unwrap();
    }
    drop(runtime);
    sql(home, "UPDATE workflow_steps SET turn_id = NULL;");
    open(home, || text("made up for"))
}

#[test]
fn a_run_of_an_older_version_that_started_before_the_due_time_does_not_replace_it() {
    let home = tempfile::tempdir().unwrap();
    let runtime = upgraded(home.path(), None);

    let runs = runtime.list_automation_runs(None).unwrap();
    assert_eq!(runs[0].status, ProductWorkflowRunStatus::Interrupted);
    assert_eq!(runs[0].started_at_ms, 0);
    assert!(interrupted(&runtime).is_empty(), "that was long ago");

    let made_up = support::run_due(&runtime);
    assert_eq!(made_up[0].summary, "made up for");
}

#[test]
fn a_run_of_an_older_version_gets_its_own_result_only() {
    for (prompt, status) in [
        ("go", ProductWorkflowRunStatus::Completed),
        ("mine", ProductWorkflowRunStatus::Interrupted),
    ] {
        let home = tempfile::tempdir().unwrap();
        let runtime = upgraded(home.path(), Some(prompt));
        assert_eq!(only_run(&runtime).status, status);
    }
}

#[test]
fn a_first_run_of_an_older_version_that_may_have_done_its_work_is_not_repeated() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), || text("answer"));
    let chat = runtime.create_conversation(None, "chat").unwrap().id;
    runtime.save_automation(automation("go")).unwrap();
    record_start(&runtime, AUTOMATION, &chat, now_ms());
    drop(runtime);
    sql(
        home.path(),
        "UPDATE workflow_steps SET turn_id = NULL, conversation_id = NULL;",
    );

    let runtime = open(home.path(), || panic!("nothing may run"));

    let run = only_run(&runtime);
    assert_eq!(run.status, ProductWorkflowRunStatus::Interrupted);
    assert_ne!(run.started_at_ms, 0);
}

#[test]
fn looking_at_one_run_leaves_the_others_of_its_conversation() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), || text("answer"));
    let chat = runtime.create_conversation(None, "chat").unwrap().id;
    let ids = [AUTOMATION, "second", "third"];
    for id in ids {
        let input = SaveAutomationInput {
            id: Some(id.into()),
            ..automation("go")
        };
        runtime.save_automation(input).unwrap();
        record_start(&runtime, id, &chat, now_ms());
    }
    drop(runtime);
    let runtime = open(home.path(), || panic!("nothing may run"));
    let run = |id: &str| WorkflowRunId::new(format!("run-{id}")).unwrap();
    assert_eq!(interrupted(&runtime).len(), 3);

    assert!(runtime.mark_run_seen(&run(ids[0])).unwrap());

    let left = interrupted(&runtime);
    assert_eq!(left.len(), 2);
    assert!(!left.contains(&AttentionSubject::Run(run(ids[0]))));
    assert!(runtime.mark_failure_seen(&chat).unwrap());
    assert!(interrupted(&runtime).is_empty());
}

#[test]
fn an_answered_run_of_version_11_is_over_and_does_not_make_the_automation_due() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), || text("answer"));
    runtime.save_automation(automation("go")).unwrap();
    let answered = runtime.run_automation_now(AUTOMATION).unwrap();
    let last = runtime.run_automation_now(AUTOMATION).unwrap();
    let planned = runtime.get_automation(AUTOMATION).unwrap().unwrap();
    let cut_off = SaveAutomationInput {
        id: Some("cut-off".into()),
        ..automation("go")
    };
    runtime.save_automation(cut_off).unwrap();
    record_start(&runtime, "cut-off", &conversation(&last), now_ms());
    let chat = conversation(&last);
    // Those versions left the mode of a run in its conversation.
    let mode = LiliaPermissionMode::Bypass;
    let set = runtime.set_conversation_lilia_permission_mode(&chat, mode);
    set.unwrap();
    drop(runtime);
    // That version did not follow what became of a run after it had asked, and recorded no costs.
    sql(
        home.path(),
        &format!(
            r#"UPDATE workflow_steps SET cost = NULL, cost_before = NULL;
               UPDATE workflow_steps SET status = 'waiting', waits_for = 'answer', summary = ''
                 WHERE run_id = '{0}';
               UPDATE workflow_runs SET status = 'waiting' WHERE id = '{0}';
               UPDATE workflow_versions SET definition_json = '{{"steps":[{{"id":"agent",
                 "kind":"agent","prompt":"go","permissionMode":"ask","costLimitCents":null,
                 "projectId":null}}]}}';
               ALTER TABLE workflow_steps DROP COLUMN at_most_mode;
               ALTER TABLE workflow_runs DROP COLUMN step_agents_json;
               DROP TABLE workflow_triggers;
               ALTER TABLE tasks DROP COLUMN principle_ids_json;
               DROP TABLE milestone_note_tasks;
               DROP TABLE milestone_notes;
               DROP TABLE project_asset_versions;
               DROP TABLE project_assets;
               DROP TABLE product_memory_versions;
               DROP TABLE product_memory_index;
               DROP TABLE product_memories;
               CREATE TABLE workflow_triggers (
                 workflow_id TEXT NOT NULL, event_sequence INTEGER NOT NULL, task_id TEXT NOT NULL,
                 chain_depth INTEGER NOT NULL, run_id TEXT,
                 PRIMARY KEY (workflow_id, event_sequence, task_id)
               );
               DELETE FROM schema_migrations WHERE version > 11;"#,
            answered.run_id
        ),
    );

    let runtime = open(home.path(), || panic!("nothing may run"));

    let runs = runtime.list_automation_runs(Some(AUTOMATION)).unwrap();
    let ended: Vec<_> = runs
        .iter()
        .map(|run| (run.run_id.as_str(), run.status, run.summary.as_str()))
        .collect();
    let completed = ProductWorkflowRunStatus::Completed;
    assert_eq!(
        ended,
        [
            (last.run_id.as_str(), completed, "answer"),
            (answered.run_id.as_str(), completed, "answer")
        ]
    );
    assert_eq!(runtime.conversation_lilia_permission_mode(&chat), mode);
    let subject = AttentionSubject::Run(WorkflowRunId::new("run-cut-off").unwrap());
    assert_eq!(interrupted(&runtime), [subject]);
    let after = runtime.get_automation(AUTOMATION).unwrap().unwrap();
    assert_eq!(after.next_run_at_ms, planned.next_run_at_ms);
    assert!(support::run_due(&runtime).is_empty());
}

#[test]
fn an_interrupted_run_without_a_conversation_can_be_looked_at() {
    let home = tempfile::tempdir().unwrap();
    let runtime = open(home.path(), || text("answer"));
    let chat = runtime.create_conversation(None, "chat").unwrap().id;
    runtime.save_automation(automation("go")).unwrap();
    record_start(&runtime, AUTOMATION, &chat, now_ms());
    drop(runtime);
    sql(
        home.path(),
        "UPDATE workflow_steps SET conversation_id = NULL;",
    );
    let runtime = open(home.path(), || panic!("nothing may run"));
    let run = WorkflowRunId::new(only_run(&runtime).run_id).unwrap();
    assert_eq!(interrupted(&runtime), [AttentionSubject::Run(run.clone())]);

    assert!(runtime.mark_run_seen(&run).unwrap());

    assert!(interrupted(&runtime).is_empty());
}

#[test]
fn another_process_sees_the_run_but_takes_it_over_only_after_the_first_one_died() {
    let home = tempfile::tempdir().unwrap();
    let paths = LiliaDataPaths::from_home(home.path());
    let mut first = start(home.path(), "when told to");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !home.path().join("started").exists() {
        assert!(Instant::now() < deadline, "the automation never started");
        std::thread::sleep(Duration::from_millis(20));
    }

    assert!(matches!(
        HomeWriter::acquire(&paths, WriterRole::Desktop),
        Err(HomeWriterError::Busy { .. })
    ));
    let store = std::sync::Arc::new(SqliteProductStore::open_read_only(&paths).unwrap());
    let reader = AutomationService::new(std::sync::Arc::clone(&store));
    let [run] = &reader.list_automation_runs(None).unwrap()[..] else {
        panic!("the running automation is not recorded");
    };
    assert_eq!(run.status, ProductWorkflowRunStatus::Running);
    assert!(store.get_conversation(&conversation(run)).is_ok());

    first.kill().unwrap();
    first.wait().unwrap();
    let runtime = open(home.path(), || panic!("nothing may run"));
    let interrupted = only_run(&runtime);
    assert_eq!(interrupted.run_id, run.run_id);
    assert_eq!(interrupted.status, ProductWorkflowRunStatus::Interrupted);
}
