#![cfg(unix)]

//! Subagents whose program is killed. The program is a copy of this test binary that dies at a
//! given moment.

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lilia_contracts::{
    ConversationId, ProjectArchiveState, SubagentContinueRefusal, SubagentEndCause,
};
use lilia_harness::{
    HarnessError, LiliaHarnessOptions, LiliaHarnessRuntime, LiliaMode, LiliaPermissionMode,
    SaveAutomationInput, SubagentApprovalQueue, SubagentNode, SubagentStepState,
    SubagentTranscriptEntry,
};
use mutsuki_agent_contracts::{
    AgentRole, AgentToolCall, AgentUsage, ModelGenerateRequest, ProtocolError, ProtocolErrorClass,
    SubAgentRunStatus,
};
use serde_json::{Value, json};
use support::{FailingLogs, Reply, ScriptedAdapter, text, tool_call};

const HOME: &str = "LILIA_TEST_SUBAGENT_HOME";
const DIES: &str = "LILIA_TEST_SUBAGENT_DIES";
const TASK: &str = "LILIA_TEST_SUBAGENT_TASK";
const AUTOMATION: &str = "nightly";

fn open(home: &Path, adapter: &Arc<ScriptedAdapter>) -> LiliaHarnessRuntime {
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

fn dump(request: &ModelGenerateRequest) -> String {
    serde_json::to_string(&request.request.messages).unwrap()
}

fn is_child(request: &ModelGenerateRequest) -> bool {
    dump(request).contains("child subagent")
}

fn last_user(request: &ModelGenerateRequest) -> String {
    let mut messages = request.request.messages.iter().rev();
    messages
        .find(|message| message.role == AgentRole::User)
        .map(|message| message.content.clone())
        .unwrap_or_default()
}

fn die() -> ! {
    std::process::abort()
}

fn refused_by_the_model() -> ProtocolError {
    ProtocolError {
        code: "agent.adapter.http_status".into(),
        class: ProtocolErrorClass::NonRetryable,
        message: "refused".into(),
        retry_after_ms: None,
    }
}

fn shell(script: &str) -> Reply {
    let input = json!({ "program": "sh", "args": ["-c", script] });
    tool_call("run", "terminal.exec", input)
}

fn write_file(name: &str) -> Reply {
    let input = json!({ "path": name, "content": "half" });
    tool_call("write", "workspace.write_file", input)
}

/// The stored logs.
fn logs(home: &Path) -> Vec<(String, String)> {
    let db = rusqlite::Connection::open(home.join("agent/sessions.sqlite3")).unwrap();
    let mut all = db
        .prepare("SELECT session_id, payload_json FROM agent_sessions ORDER BY session_id")
        .unwrap();
    all.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Why it cannot be continued, which is what its row says as well.
fn stays(
    runtime: &LiliaHarnessRuntime,
    chat: &ConversationId,
    subagent_id: &str,
) -> SubagentContinueRefusal {
    let nodes = runtime.conversation_subagents(chat).unwrap();
    let shown = runtime.subagent_overviews(chat, &nodes)[subagent_id].refusal;
    let refused = refusal(runtime.continue_subagent(chat, subagent_id));
    if matches!(
        nodes[0].status,
        SubAgentRunStatus::Failed | SubAgentRunStatus::Cancelled
    ) {
        assert_eq!(shown, Some(refused));
    }
    refused
}

fn child_log(home: &Path) -> Option<String> {
    let mut logs = logs(home).into_iter();
    logs.find(|(id, _)| id.starts_with("sess-subagent-"))
        .map(|(_, log)| log)
}

#[test]
#[ignore = "the process that the tests below kill"]
fn delegate_and_die() {
    let Some(home) = std::env::var_os(HOME) else {
        return;
    };
    let home = Path::new(&home).to_owned();
    let dies = std::env::var(DIES).unwrap();
    let setup: Value = serde_json::from_str(&std::env::var(TASK).unwrap()).unwrap();
    let mut task = json!({ "prompt": "look around", "role": "implementer" });
    let changes = setup["task"].as_object().into_iter().flatten();
    for (key, value) in changes {
        task[key] = value.clone();
    }
    let mut child_steps = 0;
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script({
        let home = home.clone();
        move |request| -> Reply {
            if is_child(request) {
                child_steps += 1;
                let script = format!("echo ran >> ran.txt; kill -9 {}", std::process::id());
                return match (dies.as_str(), child_steps) {
                    ("before the first answer", _) => die(),
                    ("during a tool", _) => shell(&script),
                    ("while its parent waits", _) => shell(&format!("sleep 1; {script}")),
                    ("between two steps", 1) => write_file("made.txt"),
                    ("between two steps", _) => die(),
                    ("during the first of two tools", _) => {
                        let list = json!({ "path": "." });
                        let calls = [
                            (
                                "run",
                                "terminal.exec",
                                json!({ "program": "sh", "args": ["-c", script] }),
                            ),
                            ("list", "workspace.list_dir", list),
                        ];
                        let calls = calls.map(|(call_id, name, input)| AgentToolCall {
                            call_id: call_id.into(),
                            name: name.into(),
                            input,
                        });
                        support::reply("", calls.into(), AgentUsage::new(12, 6))
                    }
                    ("after it was refused", _) => Err(refused_by_the_model()),
                    _ => text("CHILD FINDINGS"),
                };
            }
            parent_steps += 1;
            if parent_steps == 1 {
                let input = json!({ "tasks": [task], "background": true });
                return tool_call("spawn", "subagent.spawn", input);
            }
            if dies == "after it was refused" {
                if parent_steps == 3 {
                    die();
                }
                let wait = json!({ "timeout_seconds": 30 });
                return tool_call("wait", "subagent.wait", wait);
            }
            if dies == "before the delivery" {
                if parent_steps == 2 {
                    return write_file("changed.txt");
                }
                let home = home.clone();
                std::thread::spawn(move || {
                    let has_ended =
                        || child_log(&home).is_some_and(|log| log.contains("final_response"));
                    while !has_ended() || !home.join("workspace/busy").exists() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    die();
                });
                return shell("touch busy; sleep 30");
            }
            text("waiting for it")
        }
    });
    let runtime = open(&home, &adapter);
    if setup["automation"] == true {
        runtime
            .save_automation(SaveAutomationInput {
                id: Some(AUTOMATION.into()),
                name: "Nightly".into(),
                prompt: "go".into(),
                interval_secs: 3_600,
                permission_mode: Some(LiliaPermissionMode::Bypass),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        support::run_due(&runtime);
        return;
    }
    let conversation = runtime.create_conversation(None, "delegate").unwrap();
    let mode = setup["mode"].as_str().unwrap_or("bypass");
    let mode = LiliaPermissionMode::from_str_lossy(mode).unwrap();
    runtime
        .set_conversation_lilia_permission_mode(&conversation.id, mode)
        .unwrap();
    std::fs::write(home.join("conversation"), conversation.id.as_str()).unwrap();
    let _ = runtime.run_conversation_prompt(&conversation.id, "go");
}

fn kill_with(home: &Path, dies: &str, setup: &Value) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "delegate_and_die", "--ignored", "--nocapture"])
        .env(HOME, home)
        .env(DIES, dies)
        .env(TASK, setup.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), None, "the process ended by itself");
}

fn kill(home: &Path, dies: &str, setup: &Value) -> ConversationId {
    kill_with(home, dies, setup);
    ConversationId::new(std::fs::read_to_string(home.join("conversation")).unwrap()).unwrap()
}

fn silent() -> Arc<ScriptedAdapter> {
    ScriptedAdapter::with_script(|_| panic!("nothing may ask the model"))
}

fn only_subagent(runtime: &LiliaHarnessRuntime, chat: &ConversationId) -> SubagentNode {
    let mut nodes = runtime.conversation_subagents(chat).unwrap();
    assert_eq!(nodes.len(), 1, "{nodes:?}");
    nodes.remove(0)
}

fn wait_until_idle(runtime: &LiliaHarnessRuntime, chat: &ConversationId) {
    let begun = Instant::now();
    while runtime.has_working_subagent(chat) {
        assert!(begun.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_end(runtime: &LiliaHarnessRuntime, chat: &ConversationId) -> SubagentNode {
    wait_until_idle(runtime, chat);
    only_subagent(runtime, chat)
}

fn refusal(result: Result<(), HarnessError>) -> SubagentContinueRefusal {
    match result {
        Err(HarnessError::SubagentStays(refusal)) => refusal,
        other => panic!("{other:?}"),
    }
}

/// Lets the only subagent go on until it ends. Returns the requests that it made.
fn go_on(
    runtime: &LiliaHarnessRuntime,
    chat: &ConversationId,
    adapter: &Arc<ScriptedAdapter>,
) -> Vec<ModelGenerateRequest> {
    let before = adapter.requests().len();
    let id = only_subagent(runtime, chat).subagent_id;
    runtime.continue_subagent(chat, &id).unwrap();
    wait_for_end(runtime, chat);
    adapter.requests().split_off(before)
}

fn tools_of(request: &ModelGenerateRequest) -> Vec<String> {
    let tools = request.tools.iter();
    tools.map(|tool| tool.name.clone()).collect()
}

fn git(directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn repository(home: &Path) {
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    git(&workspace, &["init", "-q", "-b", "main"]);
    git(&workspace, &["config", "user.email", "test@example.com"]);
    git(&workspace, &["config", "user.name", "Test"]);
    std::fs::write(workspace.join("base.txt"), "base\n").unwrap();
    git(&workspace, &["add", "."]);
    git(&workspace, &["commit", "-q", "-m", "base"]);
}

fn isolated() -> Value {
    json!({ "task": { "isolate_worktree": true } })
}

#[test]
fn a_subagent_whose_program_died_does_not_run_for_ever() {
    for dies in [
        "before the first answer",
        "during a tool",
        "while its parent waits",
        "between two steps",
    ] {
        let home = tempfile::tempdir().unwrap();
        let chat = kill(home.path(), dies, &json!({}));

        let runtime = open(home.path(), &silent());
        let node = only_subagent(&runtime, &chat);
        assert_eq!(node.status, SubAgentRunStatus::Failed, "{dies}: {node:?}");
        assert_eq!(node.end_cause, Some(SubagentEndCause::Interrupted));
        drop(runtime);

        let settled = logs(home.path());
        let runtime = open(home.path(), &silent());
        assert_eq!(only_subagent(&runtime, &chat), node);
        assert!(logs(home.path()) == settled, "{dies}: it wrote again");
    }
}

#[test]
fn a_result_that_nobody_received_before_the_program_died_is_delivered_once() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the delivery", &json!({}));

    let runtime = open(home.path(), &silent());
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.status, SubAgentRunStatus::Completed, "{node:?}");
    assert_eq!(
        (node.summary.as_str(), node.end_cause),
        ("CHILD FINDINGS", None)
    );
    drop(runtime);

    // Starting the program does not count as receiving it.
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let deliveries = || {
        let requests = adapter.requests();
        let told = requests.iter().map(last_user);
        told.filter(|message| message.contains("CHILD FINDINGS"))
            .count()
    };
    let runtime = open(home.path(), &adapter);
    runtime.run_conversation_prompt(&chat, "go on").unwrap();
    assert_eq!(deliveries(), 1);
    runtime.run_conversation_prompt(&chat, "and now?").unwrap();
    assert_eq!(deliveries(), 1);
    drop(runtime);
    let runtime = open(home.path(), &adapter);
    runtime.run_conversation_prompt(&chat, "still?").unwrap();
    assert_eq!(deliveries(), 1);
}

#[test]
fn a_result_is_delivered_although_the_database_did_not_give_the_conversation_at_first() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the delivery", &json!({}));
    let is_parent = "session_id NOT LIKE 'sess-subagent-%'";
    let failing = FailingLogs::new(home.path(), "next_event_sequence", is_parent);
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    drop(failing);

    for _ in 0..2 {
        runtime.run_conversation_prompt(&chat, "go on").unwrap();
    }

    let requests = adapter.requests();
    let told = requests.iter().map(last_user);
    let deliveries = told.filter(|message| message.contains("CHILD FINDINGS"));
    assert_eq!(deliveries.count(), 1);
}

const IS_CHILD: &str = "session_id LIKE 'sess-subagent-%'";

fn damage_child_logs(home: &Path) {
    let db = rusqlite::Connection::open(home.join("agent/sessions.sqlite3")).unwrap();
    let damage = format!("UPDATE agent_sessions SET payload_json = '{{' WHERE {IS_CHILD}");
    assert!(db.execute(&damage, []).unwrap() > 0);
}

/// As if the program had died before the logs of the conversations got a status of a subagent.
fn forget_statuses(home: &Path) {
    let db = rusqlite::Connection::open(home.join("agent/sessions.sqlite3")).unwrap();
    let logs = format!("SELECT session_id, payload_json FROM agent_sessions WHERE NOT {IS_CHILD}");
    let mut logs = db.prepare(&logs).unwrap();
    let logs = logs.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
    let logs: Vec<(String, String)> = logs.unwrap().map(Result::unwrap).collect();
    for (session, log) in logs {
        let mut log: Value = serde_json::from_str(&log).unwrap();
        let events = log["events"].as_array_mut().unwrap();
        events.retain(|event| event["event"]["type"] != "sub_agent_status");
        for (event, sequence) in events.iter_mut().zip(1..) {
            event["sequence"] = json!(sequence);
        }
        let last = events.len();
        log["next_event_sequence"] = json!(last);
        db.execute(
            "UPDATE agent_sessions SET payload_json = ?1, next_event_sequence = ?2
             WHERE session_id = ?3",
            rusqlite::params![log.to_string(), last as i64, session],
        )
        .unwrap();
    }
    db.execute("DELETE FROM session_summaries", []).unwrap();
}

#[test]
fn a_result_whose_log_the_database_did_not_give_at_first_is_delivered_once() {
    for (starts_again, has_status) in [(false, true), (true, true), (false, false)] {
        let home = tempfile::tempdir().unwrap();
        let chat = kill(home.path(), "before the delivery", &json!({}));
        if !has_status {
            forget_statuses(home.path());
        }
        let failing = FailingLogs::new(home.path(), "next_event_sequence", IS_CHILD);
        let adapter = ScriptedAdapter::new(vec![text("ok")]);
        let mut runtime = open(home.path(), &adapter);
        for _ in 0..2 {
            let shown = runtime.conversation_messages(&chat).unwrap();
            assert!(!shown.is_empty(), "it can still be read");
            let nodes = runtime.conversation_subagents(&chat).unwrap();
            runtime.subagent_overviews(&chat, &nodes);
            let refused = runtime.run_conversation_prompt(&chat, "go on").unwrap_err();
            assert!(matches!(refused, HarnessError::Persistence(_)));
            let refused = refused.to_string();
            assert_eq!(refused.matches("persistence error").count(), 1, "{refused}");
        }
        if starts_again {
            drop((runtime, failing));
            runtime = open(home.path(), &adapter);
        } else {
            drop(failing);
        }

        for _ in 0..2 {
            runtime.run_conversation_prompt(&chat, "go on").unwrap();
        }

        let node = only_subagent(&runtime, &chat);
        assert_eq!(node.status, SubAgentRunStatus::Completed);
        let requests = adapter.requests();
        let told = requests.iter().map(last_user);
        let deliveries = told.filter(|message| message.contains("CHILD FINDINGS"));
        let case = format!("starts again: {starts_again}, status: {has_status}");
        assert_eq!(deliveries.count(), 1, "{case}");
    }
}

#[test]
fn a_result_is_kept_if_the_log_of_the_conversation_fails_once_the_other_can_be_read() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the delivery", &json!({}));
    let failing = FailingLogs::new(home.path(), "next_event_sequence", IS_CHILD);
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    drop(failing);
    let is_parent = format!("NOT {IS_CHILD}");
    let failing = FailingLogs::new(home.path(), "next_event_sequence", &is_parent);
    runtime.run_conversation_prompt(&chat, "go on").unwrap_err();
    drop(failing);

    runtime.run_conversation_prompt(&chat, "go on").unwrap();

    let told = last_user(&adapter.requests().pop().unwrap());
    assert!(told.contains("CHILD FINDINGS"));
}

#[test]
fn a_fork_is_not_told_that_a_result_from_before_it_is_gone() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the delivery", &json!({}));
    damage_child_logs(home.path());
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    let fork = runtime.fork_conversation(&chat, None).unwrap().id;
    runtime.delete_conversation(&chat).unwrap();
    drop(runtime);

    let runtime = open(home.path(), &adapter);
    runtime.run_conversation_prompt(&fork, "go on").unwrap();

    assert!(!hears_of_a_subagent(&adapter));
}

#[test]
fn a_result_that_the_agent_waited_for_is_not_delivered_again() {
    for background in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let mut parent_steps = 0;
        let adapter = ScriptedAdapter::with_script(move |request| {
            if is_child(request) {
                return text("CHILD FINDINGS");
            }
            parent_steps += 1;
            match (parent_steps, background) {
                (1, _) => {
                    let input = json!({ "prompt": "look around", "background": background });
                    tool_call("spawn", "subagent.spawn", input)
                }
                (2, true) => tool_call("wait", "subagent.wait", json!({ "timeout_seconds": 30 })),
                _ => text("ok"),
            }
        });
        let runtime = open(home.path(), &adapter);
        let chat = runtime.create_conversation(None, "delegate").unwrap().id;
        runtime.run_conversation_prompt(&chat, "go").unwrap();
        drop(runtime);
        let go_on = || {
            let runtime = open(home.path(), &adapter);
            runtime.run_conversation_prompt(&chat, "go on").unwrap();
        };
        go_on();
        // Unlike with `FailingLogs`, the database still takes new logs.
        let db = rusqlite::Connection::open(home.path().join("agent/sessions.sqlite3")).unwrap();
        let fails = "abs(-9223372036854775807 - 1)";
        db.execute_batch(&format!(
            "ALTER TABLE session_summaries RENAME TO kept_summaries;
             CREATE VIEW session_summaries AS
             SELECT session_id, version, next_event_sequence, updated_at,
                    CASE WHEN {IS_CHILD} THEN {fails} ELSE summary_json END AS summary_json
             FROM kept_summaries;"
        ))
        .unwrap();
        go_on();
        db.execute_batch(
            "DROP VIEW session_summaries;
             ALTER TABLE kept_summaries RENAME TO session_summaries;",
        )
        .unwrap();
        drop(db);
        damage_child_logs(home.path());
        go_on();
        let requests = adapter.requests();
        let told = |request| last_user(request).contains("<subagent-result");
        assert!(!requests.iter().any(told), "background: {background}");
    }
}

#[test]
fn a_result_follows_a_compaction_but_not_a_fork() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the delivery", &json!({}));
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    let fork = runtime.fork_conversation(&chat, None).unwrap();
    runtime.run_conversation_prompt(&fork.id, "go on").unwrap();
    drop(runtime);

    let runtime = open(home.path(), &adapter);
    runtime.compact_conversation_session(&chat).unwrap();
    drop(runtime);
    let runtime = open(home.path(), &adapter);
    assert!(
        !adapter
            .requests()
            .iter()
            .any(|request| last_user(request).contains("<subagent-result"))
    );
    runtime.run_conversation_prompt(&chat, "go on").unwrap();
    let last = adapter.requests().pop().unwrap();
    assert!(last_user(&last).contains("CHILD FINDINGS"));
}

fn hears_of_a_subagent(adapter: &ScriptedAdapter) -> bool {
    let requests = adapter.requests();
    let mut told = requests.iter().filter(|request| !is_child(request));
    told.any(|request| last_user(request).contains("<subagent-result"))
}

/// The ways in which the user gives up the first turn.
const GIVES_UP: [fn(&LiliaHarnessRuntime, &ConversationId); 3] = [
    |runtime, chat| {
        runtime
            .edit_and_resend_user_message(chat, 0, "something else")
            .unwrap();
    },
    |runtime, chat| {
        runtime.regenerate_last_reply(chat).unwrap();
    },
    |runtime, chat| {
        let checkpoints = runtime.list_conversation_checkpoints(chat).unwrap();
        let first = &checkpoints[0].turn_id;
        runtime
            .restore_conversation_checkpoint_with_options(chat, first, true)
            .unwrap();
        runtime.run_conversation_prompt(chat, "go on").unwrap();
    },
];

#[test]
fn a_result_is_not_for_the_turn_that_replaced_the_one_that_asked_for_it() {
    for (way, give_up) in GIVES_UP.into_iter().enumerate() {
        let home = tempfile::tempdir().unwrap();
        let chat = kill(home.path(), "before the delivery", &json!({}));
        let adapter = ScriptedAdapter::new(vec![text("ok")]);
        let runtime = open(home.path(), &adapter);
        give_up(&runtime, &chat);
        runtime.run_conversation_prompt(&chat, "and now?").unwrap();
        assert!(!hears_of_a_subagent(&adapter), "way {way}");
        drop(runtime);
        let runtime = open(home.path(), &adapter);
        runtime.run_conversation_prompt(&chat, "still?").unwrap();
        assert!(!hears_of_a_subagent(&adapter), "way {way}, later");
    }
}

#[test]
fn a_turn_does_not_wait_for_what_a_dropped_turn_started() {
    for (way, give_up) in GIVES_UP.into_iter().enumerate() {
        let home = tempfile::tempdir().unwrap();
        let may_end = home.path().join("may end");
        let mut parent_steps = 0;
        let adapter = ScriptedAdapter::with_script({
            let may_end = may_end.clone();
            move |request| {
                if is_child(request) {
                    let wait = format!(
                        "while [ ! -e '{}' ]; do sleep 0.02; done",
                        may_end.display()
                    );
                    return match dump(request).contains("\"call_id\":\"run\"") {
                        true => text("CHILD FINDINGS"),
                        false => shell(&wait),
                    };
                }
                parent_steps += 1;
                match parent_steps {
                    1 => write_file("made.txt"),
                    2 => {
                        let input = json!({
                            "prompt": "look around", "role": "implementer", "background": true,
                        });
                        tool_call("spawn", "subagent.spawn", input)
                    }
                    3 => Err(refused_by_the_model()),
                    _ => text("ok"),
                }
            }
        });
        let runtime = open(home.path(), &adapter);
        let chat = runtime.create_conversation(None, "delegate").unwrap().id;
        runtime
            .set_conversation_lilia_permission_mode(&chat, LiliaPermissionMode::Bypass)
            .unwrap();
        let _ = runtime.run_conversation_prompt(&chat, "go");
        assert!(runtime.has_working_subagent(&chat));

        give_up(&runtime, &chat);
        std::fs::write(&may_end, "").unwrap();
        let begun = Instant::now();
        let has_ended = || child_log(home.path()).is_some_and(|log| log.contains("final_response"));
        while !has_ended() {
            assert!(begun.elapsed() < Duration::from_secs(30), "way {way}");
            std::thread::sleep(Duration::from_millis(10));
        }
        runtime.run_conversation_prompt(&chat, "and now?").unwrap();
        assert!(!hears_of_a_subagent(&adapter), "way {way}");
    }
}

#[test]
fn a_result_whose_delivery_cannot_be_noted_waits_for_the_next_turn() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the delivery", &json!({}));
    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    let change = |sql: &str| {
        let db = rusqlite::Connection::open(home.path().join("agent/sessions.sqlite3")).unwrap();
        db.execute_batch(sql).unwrap();
    };
    change(
        "CREATE TRIGGER full BEFORE INSERT ON agent_sessions
         WHEN NEW.session_id LIKE 'sess-subagent-%'
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    );
    runtime.run_conversation_prompt(&chat, "go on").unwrap();
    assert!(!hears_of_a_subagent(&adapter));
    change("DROP TRIGGER full");
    runtime.run_conversation_prompt(&chat, "and now?").unwrap();
    assert!(hears_of_a_subagent(&adapter));
}

#[test]
fn the_cause_of_an_end_outlives_a_program_that_dies_in_the_same_turn() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "after it was refused", &json!({}));
    let runtime = open(home.path(), &silent());
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.status, SubAgentRunStatus::Failed);
    assert_eq!(node.end_cause, Some(SubagentEndCause::ModelError));
}

#[test]
fn the_result_of_an_automation_is_not_for_the_user() {
    let home = tempfile::tempdir().unwrap();
    kill_with(
        home.path(),
        "before the delivery",
        &json!({ "automation": true }),
    );

    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    let run = runtime.list_automation_runs(None).unwrap().remove(0);
    let chat = ConversationId::new(run.conversation_id.unwrap()).unwrap();
    assert!(adapter.requests().is_empty());
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.status, SubAgentRunStatus::Completed);
    runtime
        .run_conversation_prompt(&chat, "what is up?")
        .unwrap();
    assert!(!last_user(&adapter.requests().pop().unwrap()).contains("CHILD FINDINGS"));
}

#[test]
fn the_worktree_of_a_killed_subagent_can_be_looked_at_merged_and_removed() {
    let home = tempfile::tempdir().unwrap();
    repository(home.path());
    let chat = kill(home.path(), "between two steps", &isolated());

    let runtime = open(home.path(), &silent());
    let id = only_subagent(&runtime, &chat).subagent_id;
    let diff = runtime.inspect_subagent_worktree_diff(&id).unwrap();
    assert_eq!(diff.untracked, ["made.txt"]);
    let made = home.path().join("workspace/made.txt");
    assert!(!made.exists());
    runtime.merge_subagent_worktree(&id, true).unwrap();
    assert_eq!(std::fs::read_to_string(made).unwrap(), "half");
    assert!(!Path::new(&diff.worktree_path).exists());
    let refused = stays(&runtime, &chat, &id);
    assert_eq!(refused, SubagentContinueRefusal::WorktreeGone);
}

#[test]
fn a_log_that_cannot_be_read_costs_only_its_own_subagent() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "while its parent waits", &json!({}));
    damage_child_logs(home.path());

    let adapter = ScriptedAdapter::new(vec![text("ok")]);
    let runtime = open(home.path(), &adapter);
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.status, SubAgentRunStatus::Failed);
    assert_eq!(node.end_cause, Some(SubagentEndCause::Interrupted));
    let refused = stays(&runtime, &chat, &node.subagent_id);
    assert_eq!(refused, SubagentContinueRefusal::NoRecord);
    runtime.run_conversation_prompt(&chat, "go on").unwrap();
    assert_eq!(child_log(home.path()).unwrap(), "{");
}

#[test]
fn the_agent_is_told_once_that_the_result_in_a_damaged_log_is_gone() {
    for (dies, starts_again, has_status) in [
        ("before the delivery", false, true),
        ("before the delivery", true, true),
        ("before the delivery", false, false),
        ("while its parent waits", true, true),
    ] {
        let home = tempfile::tempdir().unwrap();
        let chat = kill(home.path(), dies, &json!({}));
        if !has_status {
            forget_statuses(home.path());
        }
        damage_child_logs(home.path());
        let adapter = ScriptedAdapter::new(vec![text("ok")]);
        let mut runtime = open(home.path(), &adapter);
        if starts_again {
            drop(runtime);
            runtime = open(home.path(), &adapter);
        }

        runtime.run_conversation_prompt(&chat, "go on").unwrap();
        runtime.run_conversation_prompt(&chat, "go on").unwrap();
        drop(runtime);
        let runtime = open(home.path(), &adapter);
        runtime.run_conversation_prompt(&chat, "go on").unwrap();

        let requests = adapter.requests();
        let lost = lilia_contracts::harness_subagent_lost_result();
        let told = requests.iter().map(last_user);
        let told = told.filter(|message| message.contains(lost)).count();
        assert_eq!(
            told, 1,
            "{dies}, starts again: {starts_again}, status: {has_status}"
        );
    }
}

#[test]
fn a_continued_subagent_knows_what_it_did_and_which_result_is_unknown() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(
        home.path(),
        "during a tool",
        &json!({ "task": { "title": "  Count\nfiles " } }),
    );
    let adapter = ScriptedAdapter::with_script(|request| {
        text(if is_child(request) { "ALL DONE" } else { "ok" })
    });
    let runtime = open(home.path(), &adapter);
    let node = only_subagent(&runtime, &chat);
    let mut overviews = runtime.subagent_overviews(&chat, std::slice::from_ref(&node));
    let id = node.subagent_id;
    let overview = overviews.remove(&id).unwrap();
    assert_eq!(overview.refusal, None);
    assert_eq!(overview.progress.title.as_deref(), Some("Count files"));
    assert_eq!(overview.progress.role.as_deref(), Some("implementer"));
    assert_eq!(
        (overview.progress.steps, overview.progress.max_steps),
        (1, Some(24))
    );

    let requests = go_on(&runtime, &chat, &adapter);

    assert_eq!(requests.len(), 1);
    let messages = &requests[0].request.messages;
    let of = |role: AgentRole| messages.iter().filter(move |message| message.role == role);
    assert_eq!(of(AgentRole::User).count(), 2);
    let asked = of(AgentRole::Assistant).next().unwrap();
    let asked = asked.metadata.as_ref().unwrap();
    let results: Vec<_> = of(AgentRole::Tool).collect();
    assert_eq!(results.len(), 1);
    let result = results[0].metadata.as_ref().unwrap();
    assert_eq!(result["call_id"], asked["tool_calls"][0]["call_id"]);
    assert!(results[0].content.contains("unknown"));
    let ran = std::fs::read_to_string(home.path().join("workspace/ran.txt")).unwrap();
    assert_eq!(ran, "ran\n");

    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.subagent_id, id);
    assert_eq!(node.status, SubAgentRunStatus::Completed);
    let refused = stays(&runtime, &chat, &id);
    assert_eq!(refused, SubagentContinueRefusal::Completed);
    let transcript = runtime.subagent_transcript(&id).unwrap();
    let [
        SubagentTranscriptEntry::Step { state, .. },
        SubagentTranscriptEntry::Text(said),
    ] = transcript.as_slice()
    else {
        panic!("{transcript:?}");
    };
    assert_eq!(*state, SubagentStepState::Unknown);
    assert_eq!(said, "ALL DONE");
    runtime.run_conversation_prompt(&chat, "go on").unwrap();
    assert!(last_user(&adapter.requests().pop().unwrap()).contains("ALL DONE"));
}

#[test]
fn a_continued_subagent_knows_which_calls_were_never_begun() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "during the first of two tools", &json!({}));
    let adapter = ScriptedAdapter::new(vec![text("ALL DONE")]);
    let runtime = open(home.path(), &adapter);
    let requests = go_on(&runtime, &chat, &adapter);
    let messages = requests[0].request.messages.iter();
    let results: Vec<_> = messages
        .filter(|message| message.role == AgentRole::Tool)
        .map(|message| {
            let call = message.metadata.as_ref().unwrap()["call_id"]
                .as_str()
                .unwrap();
            (call, message.content.as_str())
        })
        .collect();
    let unknown = lilia_contracts::harness_subagent_unknown_result();
    let not_run = lilia_contracts::harness_subagent_not_run();
    assert_eq!(results, [("run", unknown), ("list", not_run)]);
    let id = only_subagent(&runtime, &chat).subagent_id;
    let shown = runtime.subagent_transcript(&id).unwrap();
    let steps = shown
        .iter()
        .filter(|entry| matches!(entry, SubagentTranscriptEntry::Step { .. }));
    assert_eq!(steps.count(), 1, "{shown:?}");
}

#[test]
fn a_continued_subagent_that_dies_again_can_be_continued_again() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the first answer", &json!({}));
    let failing = ScriptedAdapter::new(vec![Err(refused_by_the_model())]);
    let runtime = open(home.path(), &failing);
    go_on(&runtime, &chat, &failing);
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.end_cause, Some(SubagentEndCause::ModelError));
    failing.set_script(|_| text("ALL DONE"));
    let requests = go_on(&runtime, &chat, &failing);
    assert_eq!(dump(&requests[0]).matches("look around").count(), 1);
    let node = only_subagent(&runtime, &chat);
    assert_eq!(
        (node.status, node.end_cause),
        (SubAgentRunStatus::Completed, None)
    );
}

#[test]
fn a_continued_subagent_goes_on_in_its_worktree() {
    let home = tempfile::tempdir().unwrap();
    repository(home.path());
    let chat = kill(home.path(), "between two steps", &isolated());
    let mut steps = 0;
    let adapter = ScriptedAdapter::with_script(move |_| {
        steps += 1;
        match steps {
            1 => write_file("more.txt"),
            _ => text("ALL DONE"),
        }
    });
    let runtime = open(home.path(), &adapter);
    runtime
        .set_conversation_lilia_permission_mode(&chat, LiliaPermissionMode::Bypass)
        .unwrap();
    go_on(&runtime, &chat, &adapter);
    let id = only_subagent(&runtime, &chat).subagent_id;
    let diff = runtime.inspect_subagent_worktree_diff(&id).unwrap();
    assert_eq!(diff.untracked, ["made.txt", "more.txt"]);
    assert!(!home.path().join("workspace/more.txt").exists());
}

#[test]
fn a_subagent_that_failed_before_it_changed_anything_goes_on_from_the_same_commit() {
    let home = tempfile::tempdir().unwrap();
    repository(home.path());
    let workspace = home.path().join("workspace");
    let chat = kill(home.path(), "after it was refused", &isolated());
    let commit = git(&workspace, &["rev-parse", "HEAD"]);
    git(
        &workspace,
        &["commit", "-q", "--allow-empty", "-m", "later"],
    );
    let mut steps = 0;
    let adapter = ScriptedAdapter::with_script(move |_| {
        steps += 1;
        match steps {
            1 => write_file("more.txt"),
            _ => text("ALL DONE"),
        }
    });
    let runtime = open(home.path(), &adapter);
    runtime
        .set_conversation_lilia_permission_mode(&chat, LiliaPermissionMode::Bypass)
        .unwrap();
    go_on(&runtime, &chat, &adapter);
    let id = only_subagent(&runtime, &chat).subagent_id;
    let diff = runtime.inspect_subagent_worktree_diff(&id).unwrap();
    assert_eq!(diff.untracked, ["more.txt"]);
    let worktree = Path::new(&diff.worktree_path);
    assert_eq!(git(worktree, &["rev-parse", "HEAD"]), commit);
}

#[test]
fn stopping_a_continued_subagent_keeps_the_work_in_its_worktree() {
    let home = tempfile::tempdir().unwrap();
    repository(home.path());
    let chat = kill(home.path(), "between two steps", &isolated());
    let adapter = ScriptedAdapter::with_script(|_| shell("rm -rf made.txt"));
    let runtime = open(home.path(), &adapter);
    runtime
        .set_conversation_lilia_permission_mode(&chat, LiliaPermissionMode::Ask)
        .unwrap();
    let queue = Arc::new(SubagentApprovalQueue::default());
    runtime.set_subagent_approval_broker(Some(queue.clone()));
    let id = only_subagent(&runtime, &chat).subagent_id;
    runtime.continue_subagent(&chat, &id).unwrap();
    let begun = Instant::now();
    while queue.pending().is_empty() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(runtime.inspect_subagent_worktree_diff(&id).is_err());
    let refused = stays(&runtime, &chat, &id);
    assert_eq!(refused, SubagentContinueRefusal::AtWork);
    runtime.abort_subagent(&chat, &id).unwrap();
    let node = wait_for_end(&runtime, &chat);
    assert_eq!(node.end_cause, Some(SubagentEndCause::Stopped));
    while runtime.inspect_subagent_worktree_diff(&id).is_err() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    }
    let diff = runtime.inspect_subagent_worktree_diff(&id).unwrap();
    assert_eq!(diff.untracked, ["made.txt"]);
}

/// Continues a subagent that was started in `then`, now in `now`, and lets it write a file.
/// Returns whether it was written and whether somebody was asked.
fn write_after_continuing(then: Value, now: LiliaPermissionMode) -> (bool, bool) {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the first answer", &then);
    let mut steps = 0;
    let adapter = ScriptedAdapter::with_script(move |_| {
        steps += 1;
        match steps {
            1 => write_file("more.txt"),
            _ => text("ALL DONE"),
        }
    });
    let runtime = open(home.path(), &adapter);
    let queue = Arc::new(SubagentApprovalQueue::default());
    runtime.set_subagent_approval_broker(Some(queue.clone()));
    runtime
        .set_conversation_lilia_permission_mode(&chat, now)
        .unwrap();
    let id = only_subagent(&runtime, &chat).subagent_id;
    runtime.continue_subagent(&chat, &id).unwrap();
    let mut was_asked = false;
    while runtime.has_working_subagent(&chat) {
        if let Some(asked) = queue.pending().first() {
            was_asked = true;
            queue.decide(asked.id, lilia_harness::PermissionDecisionKind::Approved);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let written = home.path().join("workspace/more.txt").exists();
    (written, was_asked)
}

#[test]
fn a_continued_subagent_may_do_no_more_than_before_and_no_more_than_now() {
    let mode = |mode: &str| json!({ "mode": mode });
    let read_only = json!({ "mode": "bypass", "task": { "read_only": true } });
    use LiliaPermissionMode::{Ask, Bypass, ReadOnly};
    for (then, now, expected) in [
        (mode("bypass"), Bypass, (true, false)),
        (mode("ask"), Bypass, (true, true)),
        (mode("bypass"), Ask, (true, true)),
        (mode("read_only"), Bypass, (false, false)),
        (mode("bypass"), ReadOnly, (false, false)),
        (read_only, Bypass, (false, false)),
    ] {
        let case = format!("{then} then, {now:?} now");
        assert_eq!(write_after_continuing(then, now), expected, "{case}");
    }
}

#[test]
fn a_continued_subagent_has_only_the_tools_it_had() {
    let home = tempfile::tempdir().unwrap();
    let tools = json!({ "task": { "allowed_tools": ["workspace.read_file", "task.create"] } });
    let chat = kill(home.path(), "before the first answer", &tools);
    let adapter = ScriptedAdapter::new(vec![text("ALL DONE")]);
    let runtime = open(home.path(), &adapter);
    let requests = go_on(&runtime, &chat, &adapter);
    assert_eq!(tools_of(&requests[0]), ["workspace.read_file"]);
}

#[test]
fn a_subagent_that_reached_its_limit_can_be_continued_with_the_same_limit() {
    let home = tempfile::tempdir().unwrap();
    let (mut steps, mut parent_steps) = (0, 0);
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            steps += 1;
            return match steps {
                1 | 2 => tool_call("list", "workspace.list_dir", json!({ "path": "." })),
                _ => text("ALL DONE"),
            };
        }
        parent_steps += 1;
        if parent_steps > 1 {
            return text("ok");
        }
        let task = json!({ "prompt": "look around", "max_steps": 1 });
        tool_call("spawn", "subagent.spawn", task)
    });
    let runtime = open(home.path(), &adapter);
    let chat = runtime.create_conversation(None, "delegate").unwrap().id;
    runtime.run_conversation_prompt(&chat, "go").unwrap();
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.end_cause, Some(SubagentEndCause::StepLimit));

    assert_eq!(go_on(&runtime, &chat, &adapter).len(), 1);
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.end_cause, Some(SubagentEndCause::StepLimit));
    go_on(&runtime, &chat, &adapter);
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.status, SubAgentRunStatus::Completed);
}

/// A subagent that reached its token limit with a call that was not begun. With `then`, its
/// conversation asks it to go on.
fn stopped_before_its_call(
    home: &Path,
    then: Option<&'static str>,
) -> (LiliaHarnessRuntime, ConversationId, Arc<ScriptedAdapter>) {
    let mut parent_steps = 0;
    let adapter = ScriptedAdapter::with_script(move |request| {
        if is_child(request) {
            let has_result = dump(request).contains("agent.interrupted");
            return match has_result {
                false => tool_call("list", "workspace.list_dir", json!({ "path": "." })),
                true => text("ALL DONE"),
            };
        }
        parent_steps += 1;
        match (parent_steps, then) {
            (1, _) => {
                let task = json!({ "prompt": "look around", "max_total_tokens": 1 });
                tool_call("spawn", "subagent.spawn", task)
            }
            (2, Some(message)) => {
                let told = dump(request);
                let id = told.split("sub-").nth(1).unwrap();
                let id = id.split(['"', '\\']).next().unwrap();
                let input = json!({ "subagent_id": format!("sub-{id}"), "message": message });
                tool_call("send", "subagent.send_message", input)
            }
            _ => text("ok"),
        }
    });
    let runtime = open(home, &adapter);
    let chat = runtime.create_conversation(None, "delegate").unwrap().id;
    runtime.run_conversation_prompt(&chat, "go").unwrap();
    (runtime, chat, adapter)
}

#[test]
fn a_call_without_a_result_is_answered_for_the_model_but_not_in_the_log() {
    let home = tempfile::tempdir().unwrap();
    let (runtime, chat, adapter) = stopped_before_its_call(home.path(), None);
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.end_cause, Some(SubagentEndCause::TokenLimit));

    let requests = go_on(&runtime, &chat, &adapter);

    let messages = requests[0].request.messages.iter();
    let results: Vec<_> = messages
        .filter(|message| message.role == AgentRole::Tool)
        .map(|message| &message.metadata.as_ref().unwrap()["call_id"])
        .collect();
    assert_eq!(results, ["list"]);
    assert!(
        !child_log(home.path())
            .unwrap()
            .contains("agent.interrupted")
    );
}

#[test]
fn a_call_that_was_never_begun_is_not_a_step_of_the_subagent_that_goes_on() {
    let home = tempfile::tempdir().unwrap();
    let (runtime, chat, _) = stopped_before_its_call(home.path(), Some("go on"));
    wait_until_idle(&runtime, &chat);
    let nodes = runtime.conversation_subagents(&chat).unwrap();
    let shown: Vec<_> = nodes
        .iter()
        .flat_map(|node| runtime.subagent_transcript(&node.subagent_id).unwrap())
        .collect();
    let done = SubagentTranscriptEntry::Text("ALL DONE".into());
    assert!(shown.contains(&done), "{shown:?}");
    let mut steps = shown.iter();
    assert!(
        !steps.any(|entry| matches!(entry, SubagentTranscriptEntry::Step { .. })),
        "{shown:?}"
    );
}

#[test]
fn a_subagent_is_not_continued_where_that_makes_no_sense() {
    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join("workspace/.claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    let definition = agents.join("scout.md");
    std::fs::write(
        &definition,
        "---\nname: scout\ndescription: looks around\n---\nYou are a scout.",
    )
    .unwrap();
    let scout = json!({ "task": { "role": "scout" } });
    let chat = kill(home.path(), "before the first answer", &scout);
    let runtime = open(home.path(), &silent());
    let id = only_subagent(&runtime, &chat).subagent_id;
    let refused = |chat: &ConversationId| stays(&runtime, chat, &id);

    let fork = runtime.fork_conversation(&chat, None).unwrap();
    assert_eq!(
        refused(&fork.id),
        SubagentContinueRefusal::OfOtherConversation
    );
    let store = runtime.product_store();
    store.set_conversation_archived(&chat, true).unwrap();
    assert_eq!(
        refused(&chat),
        SubagentContinueRefusal::ConversationArchived
    );
    store.set_conversation_archived(&chat, false).unwrap();
    let mut project = {
        let conversation = store.get_conversation(&chat).unwrap();
        store.get_project(&conversation.project_id).unwrap()
    };
    project.archive = ProjectArchiveState::Archived;
    project.revision = project.revision.next();
    store.upsert_project(&project).unwrap();
    assert_eq!(refused(&chat), SubagentContinueRefusal::ProjectArchived);
    project.archive = ProjectArchiveState::Active;
    project.revision = project.revision.next();
    store.upsert_project(&project).unwrap();
    std::fs::remove_file(definition).unwrap();
    assert_eq!(refused(&chat), SubagentContinueRefusal::DefinitionGone);
}

#[test]
fn a_subagent_of_an_automation_is_not_continued() {
    let home = tempfile::tempdir().unwrap();
    let setup = json!({ "automation": true });
    kill_with(home.path(), "before the first answer", &setup);
    let runtime = open(home.path(), &silent());
    let run = runtime.list_automation_runs(None).unwrap().remove(0);
    let chat = ConversationId::new(run.conversation_id.unwrap()).unwrap();
    let id = only_subagent(&runtime, &chat).subagent_id;
    let refused = stays(&runtime, &chat, &id);
    assert_eq!(refused, SubagentContinueRefusal::OfAutomation);
}

#[test]
fn a_subagent_is_not_continued_beside_a_turn_of_its_conversation() {
    let home = tempfile::tempdir().unwrap();
    let chat = kill(home.path(), "before the first answer", &json!({}));
    let (begun, begins) = std::sync::mpsc::channel();
    let (end, ends) = std::sync::mpsc::channel::<()>();
    let adapter = ScriptedAdapter::with_script(move |_| {
        begun.send(()).unwrap();
        ends.recv().unwrap();
        let input = json!({ "program": "touch", "args": ["asked.txt"] });
        tool_call("touch", "terminal.exec", input)
    });
    let runtime = open(home.path(), &adapter);
    runtime
        .set_conversation_lilia_permission_mode(&chat, LiliaPermissionMode::Ask)
        .unwrap();
    let id = only_subagent(&runtime, &chat).subagent_id;
    let refused = || stays(&runtime, &chat, &id);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| runtime.run_conversation_prompt(&chat, "go on"));
        begins.recv().unwrap();
        assert_eq!(refused(), SubagentContinueRefusal::ConversationAtWork);
        end.send(()).unwrap();
        turn.join().unwrap().unwrap();
    });
    // Now it waits for an answer.
    assert_eq!(refused(), SubagentContinueRefusal::ConversationAtWork);
}

/// Lets a subagent go on whose worktree must be made again, and does `gone` in the meantime.
fn assert_stays_ended(gone: impl FnOnce(&LiliaHarnessRuntime, &ConversationId)) {
    let home = tempfile::tempdir().unwrap();
    repository(home.path());
    let chat = kill(home.path(), "after it was refused", &isolated());
    let runtime = open(home.path(), &silent());
    let id = only_subagent(&runtime, &chat).subagent_id;
    let worktree = home.path().join("worktrees").join(&id);
    assert!(!worktree.exists());
    let [begun, go] = ["begun", "go"].map(|name| home.path().join(name));
    let hook = home.path().join("workspace/.git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let script = format!(
        "#!/bin/sh\ntouch half-made {}\nwhile [ ! -e {} ]; do sleep 0.05; done\n",
        begun.display(),
        go.display()
    );
    std::fs::write(&hook, script).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let executor = runtime.turn_executor();
    let result = std::thread::scope(|scope| {
        let start = scope.spawn(|| executor.continue_subagent(&chat, &id));
        let since = Instant::now();
        while !begun.exists() {
            assert!(!start.is_finished() && since.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(10));
        }
        let nodes = runtime.conversation_subagents(&chat).unwrap();
        let shown = runtime.subagent_overviews(&chat, &nodes)[&id].refusal;
        assert_eq!(shown, Some(SubagentContinueRefusal::ConversationAtWork));
        gone(&runtime, &chat);
        std::fs::write(&go, "").unwrap();
        start.join().unwrap()
    });

    assert!(result.unwrap_err().is_cancelled());
    assert!(!runtime.has_working_subagent(&chat));
    assert!(!worktree.exists());
}

#[test]
fn a_subagent_stays_ended_if_its_conversation_is_archived_while_it_starts() {
    assert_stays_ended(|runtime, chat| {
        runtime.interrupt_conversation(chat).unwrap();
        let store = runtime.product_store();
        store.set_conversation_archived(chat, true).unwrap();
    });
}

#[test]
fn a_subagent_stays_ended_if_its_conversation_is_deleted_while_it_starts() {
    assert_stays_ended(|runtime, chat| runtime.delete_conversation(chat).unwrap());
}

#[test]
fn a_worktree_that_was_made_again_before_the_app_closed_is_used() {
    let home = tempfile::tempdir().unwrap();
    repository(home.path());
    let workspace = home.path().join("workspace");
    let chat = kill(home.path(), "after it was refused", &isolated());
    let adapter = ScriptedAdapter::with_script(|_| text("ALL DONE"));
    let runtime = open(home.path(), &adapter);
    let id = only_subagent(&runtime, &chat).subagent_id;
    let worktree = home.path().join("worktrees").join(&id);
    let path = worktree.to_str().unwrap();
    git(&workspace, &["worktree", "add", "--detach", path, "HEAD"]);

    std::fs::write(worktree.join("of-the-user.txt"), "keep").unwrap();
    let refused = stays(&runtime, &chat, &id);
    assert_eq!(refused, SubagentContinueRefusal::WorktreeOccupied);
    std::fs::remove_file(worktree.join("of-the-user.txt")).unwrap();

    assert_eq!(go_on(&runtime, &chat, &adapter).len(), 1);
    let node = only_subagent(&runtime, &chat);
    assert_eq!(node.status, SubAgentRunStatus::Completed);
    assert!(!worktree.exists());
}
