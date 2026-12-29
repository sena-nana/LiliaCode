#![cfg(unix)]

//! Conversations run next to each other; the calls of one answer keep their order.

mod support;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use lilia_contracts::ConversationId;
use lilia_harness::{
    AgentRunResult, AgentRunStatus, ChangeScope, CheckpointRestorePreview, ConversationRunState,
    HarnessError, HookEvent, HookRule, HookScope, LiliaHarnessOptions, LiliaHarnessRuntime,
    LiliaMode, LiliaPermissionMode, McpConfigScope, McpServerConfig, PermissionDecisionKind,
    PermissionRule, PermissionRuleAction, RestoreAnyway, RestoreChoice,
};
use mutsuki_agent_contracts::{AgentRole, AgentToolCall, AgentUsage, ModelGenerateRequest};
use serde_json::{Value, json};
use support::{Reply, ScriptedAdapter, reply, text};

/// Keeps a command running until the test creates `go`.
const HOLD: &str = "while [ ! -e go ]; do sleep 0.02; done";

struct Fixture {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    runtime: LiliaHarnessRuntime,
}

/// The prompt is the list of calls the model makes; it answers "done" after their results.
fn follow_prompt(request: &ModelGenerateRequest) -> Reply {
    let messages = &request.request.messages;
    let (prompt, calls) = messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| {
            let calls = serde_json::from_str::<Vec<(String, Value)>>(&message.content).ok()?;
            (message.role == AgentRole::User).then_some((index, calls))
        })
        .expect("a prompt");
    if messages[prompt..]
        .iter()
        .any(|message| message.role == AgentRole::Tool)
    {
        return text("done");
    }
    let calls = calls
        .into_iter()
        .enumerate()
        .map(|(index, (name, input))| AgentToolCall {
            call_id: format!("call-{index}"),
            name,
            input,
        })
        .collect();
    reply("", calls, AgentUsage::new(10, 5))
}

fn shell(script: impl Into<String>) -> (String, Value) {
    let input = json!({ "program": "sh", "args": ["-c", script.into()] });
    ("terminal.exec".into(), input)
}

fn held(started: &str) -> (String, Value) {
    shell(format!("touch {started}; {HOLD}; touch {started}-ended"))
}

fn open(home: &Path, workspace: &Path) -> LiliaHarnessRuntime {
    let adapter = ScriptedAdapter::with_script(follow_prompt);
    LiliaHarnessRuntime::open_with_options(
        support::writer(home),
        LiliaMode::Code,
        LiliaHarnessOptions {
            workspace_root: Some(workspace.to_path_buf()),
            providers: vec![adapter.config("scripted", "scripted-model")],
            default_provider_id: Some("scripted".into()),
            ..Default::default()
        },
    )
    .expect("open harness")
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let runtime = open(home.path(), workspace.path());
        Self {
            home,
            workspace,
            runtime,
        }
    }

    fn restart(&mut self) {
        // The old runtime has to let go of the home first.
        let elsewhere = tempfile::tempdir().unwrap();
        self.runtime = open(elsewhere.path(), self.workspace.path());
        self.runtime = open(self.home.path(), self.workspace.path());
    }

    fn conversation(&self, mode: LiliaPermissionMode) -> ConversationId {
        let conversation = self.runtime.create_conversation(None, "parallel");
        let id = conversation.unwrap().id;
        self.runtime
            .set_conversation_lilia_permission_mode(&id, mode)
            .unwrap();
        id
    }

    /// A conversation whose commands need no approval.
    fn trusted(&self) -> ConversationId {
        self.runtime
            .upsert_permission_rule(PermissionRule {
                id: "allow-sh".into(),
                tool: "terminal.exec".into(),
                command_prefix: Some("sh".into()),
                path_glob: None,
                action: PermissionRuleAction::Allow,
                enabled: true,
            })
            .unwrap();
        self.conversation(LiliaPermissionMode::Bypass)
    }

    fn run(&self, conversation: &ConversationId, calls: &[(String, Value)]) -> AgentRunResult {
        self.try_run(conversation, calls).unwrap()
    }

    fn try_run(
        &self,
        conversation: &ConversationId,
        calls: &[(String, Value)],
    ) -> Result<AgentRunResult, HarnessError> {
        let prompt = serde_json::to_string(calls).unwrap();
        self.runtime.run_conversation_prompt(conversation, &prompt)
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.workspace.path().join(name)
    }

    fn wait_for(&self, name: &str) {
        wait_until(name, || self.path(name).exists());
    }

    fn let_go(&self) {
        std::fs::write(self.path("go"), "").unwrap();
    }
}

fn wait_until(what: &str, is_true: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !is_true() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Lets held commands end even when a check fails, so that the test does not hang.
struct LetGo<'a>(&'a Path);

impl Drop for LetGo<'_> {
    fn drop(&mut self) {
        let _ = std::fs::write(self.0.join("go"), "");
    }
}

#[test]
fn a_quick_command_does_not_wait_for_long_ones_of_other_conversations() {
    let fixture = Fixture::new();
    let busy: Vec<_> = (0..6).map(|_| fixture.trusted()).collect();
    let quick = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let runs: Vec<_> = busy
            .iter()
            .enumerate()
            .map(|(index, id)| {
                let fixture = &fixture;
                // The commands that wait in one conversation do not take room from the others.
                let calls = [held(&format!("busy-{index}")), shell("true"), shell("true")];
                scope.spawn(move || fixture.run(id, &calls))
            })
            .collect();
        for index in 0..6 {
            fixture.wait_for(&format!("busy-{index}"));
        }

        let result = fixture.run(&quick, &[shell("touch quick")]);

        assert_eq!(result.status, AgentRunStatus::Completed);
        assert!(fixture.path("quick").exists());
        assert!((0..6).all(|index| !fixture.path(&format!("busy-{index}-ended")).exists()));
        fixture.let_go();
        for run in runs {
            assert_eq!(run.join().unwrap().status, AgentRunStatus::Completed);
        }
    });
}

#[test]
fn commands_of_one_answer_run_one_after_the_other() {
    let fixture = Fixture::new();
    let conversations: Vec<_> = (0..3).map(|_| fixture.trusted()).collect();
    let expected: String = (0..5)
        .map(|step| format!("{step} in\n{step} out\n"))
        .collect();
    thread::scope(|scope| {
        for (index, id) in conversations.iter().enumerate() {
            let fixture = &fixture;
            scope.spawn(move || {
                let calls: Vec<_> = (0..5)
                    .map(|step| {
                        shell(format!(
                            "echo {step} in >> log-{index}; sleep 0.05; echo {step} out >> log-{index}"
                        ))
                    })
                    .collect();
                fixture.run(id, &calls);
            });
        }
    });
    for index in 0..3 {
        let log = std::fs::read_to_string(fixture.path(&format!("log-{index}"))).unwrap();
        assert_eq!(log, expected);
    }
}

#[test]
fn stopping_a_conversation_ends_its_commands_and_no_others() {
    let fixture = Fixture::new();
    let stopped = fixture.trusted();
    let other = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let stopped_run = {
            let (fixture, id) = (&fixture, &stopped);
            scope.spawn(move || fixture.try_run(id, &[held("stopped"), shell("touch next")]))
        };
        let other_run = {
            let (fixture, id) = (&fixture, &other);
            scope.spawn(move || fixture.run(id, &[held("other"), shell("touch other-next")]))
        };
        fixture.wait_for("stopped");
        fixture.wait_for("other");

        assert!(fixture.runtime.interrupt_conversation(&stopped).unwrap());
        assert!(matches!(
            stopped_run.join().unwrap(),
            Err(HarnessError::Cancelled { .. })
        ));
        // The conversation goes on before the other one is done.
        let again = fixture.run(&stopped, &[shell("touch again")]);
        assert_eq!(again.status, AgentRunStatus::Completed);
        assert!(fixture.path("again").exists());
        assert!(!fixture.path("next").exists());
        assert!(!fixture.path("other-ended").exists());

        fixture.let_go();
        assert_eq!(other_run.join().unwrap().status, AgentRunStatus::Completed);
        assert!(fixture.path("other-next").exists());
        assert!(!fixture.path("stopped-ended").exists());
    });
}

#[test]
fn conversations_wait_for_their_own_approvals() {
    let fixture = Fixture::new();
    let [first, second] = [(); 2].map(|()| fixture.conversation(LiliaPermissionMode::Ask));
    let approve = |id: &ConversationId| {
        let pending = fixture.runtime.conversation_pending_approvals(id).unwrap();
        assert_eq!(pending.len(), 1);
        let decision = pending[0].decision(PermissionDecisionKind::Approved);
        let turn = decision.turn_id.clone();
        fixture
            .runtime
            .submit_conversation_approval(id, &turn, vec![decision])
            .unwrap()
    };
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let runs: Vec<_> = [(&first, "first"), (&second, "second")]
            .into_iter()
            .map(|(id, name)| {
                let fixture = &fixture;
                scope.spawn(move || fixture.run(id, &[held(name)]))
            })
            .collect();
        for run in runs {
            assert_eq!(run.join().unwrap().status, AgentRunStatus::WaitingApproval);
        }

        let second_run = scope.spawn(|| approve(&second));
        fixture.wait_for("second");
        assert!(!fixture.path("first").exists());
        let first_run = scope.spawn(|| approve(&first));
        fixture.wait_for("first");
        assert!(!fixture.path("second-ended").exists());

        fixture.let_go();
        assert_eq!(first_run.join().unwrap().status, AgentRunStatus::Completed);
        assert_eq!(second_run.join().unwrap().status, AgentRunStatus::Completed);
    });
}

#[test]
fn a_command_does_not_claim_files_another_conversation_writes_next_to_it() {
    let fixture = Fixture::new();
    std::fs::write(fixture.path("shared.txt"), "before\n").unwrap();
    let command = fixture.trusted();
    let writer = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let run = scope.spawn(|| {
            fixture.run(
                &command,
                &[shell(format!("touch started; {HOLD}; echo x > own.txt"))],
            )
        });
        fixture.wait_for("started");
        let edit = json!({ "path": "shared.txt", "old_text": "before", "new_text": "after" });
        let write = json!({ "path": "new.txt", "content": "new\n" });
        let calls = [
            ("workspace.edit_file".into(), edit),
            ("workspace.write_file".into(), write),
        ];
        fixture.run(&writer, &calls);
        fixture.let_go();
        run.join().unwrap();
    });
    assert_eq!(fixture.changed(&writer), ["new.txt", "shared.txt"]);
    let of_command = fixture.changed(&command);
    assert!(of_command.contains(&"own.txt".to_owned()));
    assert!(!of_command.contains(&"shared.txt".to_owned()));
    assert!(!of_command.contains(&"new.txt".to_owned()));
}

impl Fixture {
    /// Undoes the last turn. Returns the files left alone.
    fn undo(&self, conversation: &ConversationId) -> Vec<String> {
        self.undo_turns(conversation, 1)
    }

    fn undo_turns(&self, conversation: &ConversationId, count: usize) -> Vec<String> {
        let turns = self
            .runtime
            .list_conversation_checkpoints(conversation)
            .unwrap();
        let turn = &turns[turns.len() - count].turn_id;
        let preview = self
            .runtime
            .preview_conversation_checkpoint_restore(conversation, turn)
            .unwrap();
        let restored = self
            .runtime
            .restore_conversation_checkpoint(conversation, turn)
            .unwrap();
        assert_eq!(preview.not_undone, restored.not_undone);
        restored.not_undone
    }

    fn changed(&self, conversation: &ConversationId) -> Vec<String> {
        let changes = self
            .runtime
            .workspaces()
            .conversation_changes(conversation, ChangeScope::Conversation)
            .unwrap();
        changes
            .files
            .into_iter()
            .map(|file| file.diff.path)
            .collect()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.path(name), content).unwrap();
    }
}

fn edit(path: &str, old: &str, new: &str) -> (String, Value) {
    let input = json!({ "path": path, "old_text": old, "new_text": new });
    ("workspace.edit_file".into(), input)
}

#[test]
fn a_failed_edit_does_not_take_a_file_from_the_command_that_changes_it() {
    let fixture = Fixture::new();
    fixture.write("shared.txt", "before\n");
    let command = fixture.trusted();
    let writer = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let run = scope.spawn(|| {
            let script = format!("touch started; {HOLD}; echo mine > shared.txt");
            fixture.run(&command, &[shell(script)])
        });
        fixture.wait_for("started");
        fixture.run(&writer, &[edit("shared.txt", "not there", "x")]);
        fixture.let_go();
        run.join().unwrap();
    });
    assert_eq!(fixture.read("shared.txt"), "mine\n");
    assert!(fixture.undo(&command).is_empty());
    assert_eq!(fixture.read("shared.txt"), "before\n");
}

#[test]
fn undoing_keeps_what_the_command_of_another_conversation_wrote() {
    let mut fixture = Fixture::new();
    for name in ["shared.txt", "single.txt", "running.txt"] {
        fixture.write(name, "before\n");
    }
    let command = fixture.trusted();
    let writer = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let run = scope.spawn(|| {
            let script =
                format!("touch started; {HOLD}; echo command >> shared.txt; echo x > made/theirs");
            fixture.run(&command, &[shell(script)])
        });
        fixture.wait_for("started");
        let calls = [
            edit("shared.txt", "before", "after"),
            edit("single.txt", "before", "after"),
            ("workspace.create_dir".into(), json!({ "path": "made" })),
        ];
        fixture.run(&writer, &calls);
        fixture.let_go();
        run.join().unwrap();
    });
    fixture.restart();

    assert_eq!(fixture.undo(&writer), ["made", "shared.txt"]);
    assert_eq!(fixture.read("shared.txt"), "after\ncommand\n");
    assert_eq!(fixture.read("made/theirs"), "x\n");
    assert_eq!(fixture.read("single.txt"), "before\n");
}

#[test]
fn the_messages_go_only_if_the_user_was_told_what_stays() {
    let fixture = Fixture::new();
    for name in ["a.txt", "b.txt", "c.txt"] {
        fixture.write(name, "before\n");
    }
    let id = fixture.trusted();
    let calls = ["a.txt", "b.txt", "c.txt"].map(|name| edit(name, "before", "after"));
    fixture.run(&id, &calls);
    let turns = fixture.runtime.list_conversation_checkpoints(&id).unwrap();
    let turn = &turns[0].turn_id;
    let preview = || {
        let preview = fixture
            .runtime
            .preview_conversation_checkpoint_restore(&id, turn);
        preview.unwrap()
    };
    let restore = |choice: &RestoreChoice| {
        fixture
            .runtime
            .restore_conversation_checkpoint_anyway(&id, turn, choice)
    };

    fixture.write("a.txt", "by the user\n");
    let shown = preview();
    assert_eq!(shown.not_undone, ["a.txt"]);
    fixture.write("b.txt", "by the user\n");
    let choice = |shown: &CheckpointRestorePreview| RestoreChoice {
        rewind_conversation: true,
        staying: shown.not_undone.clone(),
        anyway: Vec::new(),
    };
    let restored = restore(&choice(&shown)).unwrap();
    assert_eq!(restored.not_undone, ["a.txt", "b.txt"]);
    assert!(restored.rewind_skipped);
    assert_eq!(fixture.read("c.txt"), "before\n");

    let wanted = RestoreChoice {
        anyway: vec![RestoreAnyway {
            path: shown.kept[0].path.clone(),
            digest: shown.kept[0].digest.clone(),
        }],
        ..choice(&shown)
    };
    fixture.write("a.txt", "by the user again\n");
    let refused = restore(&wanted);
    assert!(matches!(refused, Err(HarnessError::RestoreOutdated(path)) if path == "a.txt"));

    let restored = restore(&choice(&preview())).unwrap();
    assert!(!restored.rewind_skipped && restored.affected_files.is_empty());
    assert!(
        fixture
            .runtime
            .conversation_messages(&id)
            .unwrap()
            .is_empty()
    );
    assert_eq!(fixture.read("a.txt"), "by the user again\n");
}

#[test]
fn undoing_keeps_what_a_command_wrote_that_still_runs() {
    let fixture = Fixture::new();
    fixture.write("shared.txt", "before\n");
    fixture.write("single.txt", "before\n");
    let command = fixture.trusted();
    let writer = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let run = scope.spawn(|| {
            let script = format!(
                "touch started; while [ ! -e edited ]; do sleep 0.02; done; echo command >> shared.txt; touch written; {HOLD}"
            );
            fixture.run(&command, &[shell(script)])
        });
        fixture.wait_for("started");
        let calls = [
            edit("shared.txt", "before", "after"),
            edit("single.txt", "before", "after"),
        ];
        fixture.run(&writer, &calls);
        fixture.write("edited", "");
        fixture.wait_for("written");

        assert_eq!(fixture.undo(&writer), ["shared.txt"]);
        assert_eq!(fixture.read("shared.txt"), "after\ncommand\n");
        assert_eq!(fixture.read("single.txt"), "before\n");
        fixture.let_go();
        run.join().unwrap();
    });
    // The restored file is not the work of the command.
    assert!(!fixture.changed(&command).contains(&"single.txt".to_owned()));
}

#[test]
fn undoing_keeps_what_a_stopped_command_wrote() {
    let fixture = Fixture::new();
    fixture.write("shared.txt", "before\n");
    let stopped = fixture.trusted();
    let writer = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let run = scope.spawn(|| {
            let script = format!(
                "touch started; while [ ! -e edited ]; do sleep 0.02; done; echo command >> shared.txt; touch written; {HOLD}"
            );
            fixture.try_run(&stopped, &[shell(script)])
        });
        fixture.wait_for("started");
        fixture.run(&writer, &[edit("shared.txt", "before", "after")]);
        fixture.write("edited", "");
        fixture.wait_for("written");
        fixture.runtime.interrupt_conversation(&stopped).unwrap();
        assert!(run.join().unwrap().is_err());
    });
    assert_eq!(fixture.undo(&writer), ["shared.txt"]);
    assert_eq!(fixture.read("shared.txt"), "after\ncommand\n");
}

#[test]
fn conversations_that_changed_a_file_one_after_the_other_undo_it_in_reverse() {
    let fixture = Fixture::new();
    fixture.write("shared.txt", "before\n");
    let first = fixture.trusted();
    let second = fixture.trusted();
    fixture.run(&first, &[edit("shared.txt", "before", "first")]);
    fixture.run(&second, &[shell("echo second > shared.txt")]);

    assert_eq!(fixture.undo(&first), ["shared.txt"]);
    assert_eq!(fixture.read("shared.txt"), "second\n");
    assert!(fixture.undo(&second).is_empty());
    assert_eq!(fixture.read("shared.txt"), "first\n");
    assert!(fixture.undo(&first).is_empty());
    assert_eq!(fixture.read("shared.txt"), "before\n");
}

#[test]
fn a_conversation_undoes_turns_from_before_it_repeated_one() {
    for resends in [false, true] {
        let mut fixture = Fixture::new();
        fixture.write("a.txt", "before\n");
        let earlier = fixture.trusted();
        let id = fixture.trusted();
        fixture.run(&earlier, &[edit("a.txt", "before", "zero")]);
        fixture.run(&id, &[edit("a.txt", "zero", "one")]);
        fixture.run(&id, &[edit("a.txt", "one", "two")]);
        let fork = fixture.runtime.fork_conversation(&id, Some(0)).unwrap().id;
        if resends {
            let calls = serde_json::to_string(&[edit("a.txt", "two", "three")]).unwrap();
            let resent = fixture.runtime.edit_and_resend_user_message(&id, 1, &calls);
            resent.unwrap();
            assert_eq!(fixture.read("a.txt"), "three\n");
        } else {
            fixture.runtime.regenerate_last_reply(&id).unwrap();
        }
        fixture.restart();

        // The fork does not have the later turns.
        assert_eq!(fixture.undo(&fork), ["a.txt"]);
        assert!(fixture.undo_turns(&id, 1 + usize::from(resends)).is_empty());
        assert_eq!(fixture.read("a.txt"), "zero\n");
        // The replaced turn is undone as well.
        assert!(fixture.undo(&earlier).is_empty());
        assert_eq!(fixture.read("a.txt"), "before\n");
    }
}

#[test]
fn a_fork_that_repeats_a_turn_undoes_the_turns_it_started_with() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "zero\n");
    let source = fixture.trusted();
    fixture.run(&source, &[edit("a.txt", "zero", "one")]);
    fixture.run(&source, &[edit("a.txt", "one", "two")]);
    let fork = fixture.runtime.fork_conversation(&source, None).unwrap().id;
    let calls = serde_json::to_string(&[edit("a.txt", "two", "three")]).unwrap();
    let resent = fixture
        .runtime
        .edit_and_resend_user_message(&fork, 1, &calls);
    resent.unwrap();
    assert_eq!(fixture.read("a.txt"), "three\n");

    assert_eq!(fixture.undo(&source), ["a.txt"]);
    assert!(fixture.undo_turns(&fork, 2).is_empty());
    assert_eq!(fixture.read("a.txt"), "zero\n");
}

fn forget_owners(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            forget_owners(&path);
        } else if path.ends_with("manifest.json") {
            let text = std::fs::read_to_string(&path).unwrap();
            let mut manifest: Value = serde_json::from_str(&text).unwrap();
            manifest.as_object_mut().unwrap().remove("conversation_id");
            std::fs::write(&path, manifest.to_string()).unwrap();
        }
    }
}

#[test]
fn a_turn_approved_after_an_update_belongs_to_its_conversation() {
    let mut fixture = Fixture::new();
    fixture.write("a.txt", "zero\n");
    let id = fixture.trusted();
    fixture.run(&id, &[edit("a.txt", "zero", "one")]);
    let mode = |fixture: &Fixture, mode| {
        let set = fixture
            .runtime
            .set_conversation_lilia_permission_mode(&id, mode);
        set.unwrap();
    };
    mode(&fixture, LiliaPermissionMode::Ask);
    let waiting = fixture.run(&id, &[edit("a.txt", "one", "two")]);
    assert_eq!(waiting.status, AgentRunStatus::WaitingApproval);
    // Versions before did not note the owner.
    forget_owners(&fixture.home.path().join("checkpoints"));
    fixture.restart();
    let pending = fixture.runtime.conversation_pending_approvals(&id).unwrap();
    let decision = pending[0].decision(PermissionDecisionKind::Approved);
    let turn = decision.turn_id.clone();
    let approved = fixture
        .runtime
        .submit_conversation_approval(&id, &turn, vec![decision]);
    assert_eq!(approved.unwrap().status, AgentRunStatus::Completed);

    mode(&fixture, LiliaPermissionMode::Bypass);
    let calls = serde_json::to_string(&[edit("a.txt", "two", "three")]).unwrap();
    let resent = fixture.runtime.edit_and_resend_user_message(&id, 1, &calls);
    resent.unwrap();
    assert_eq!(fixture.read("a.txt"), "three\n");
    assert!(fixture.undo_turns(&id, 2).is_empty());
    assert_eq!(fixture.read("a.txt"), "zero\n");
}

#[test]
fn undoing_a_command_keeps_what_others_did_while_it_ran() {
    let fixture = Fixture::new();
    for name in ["tool.txt", "command.txt", "own.txt"] {
        fixture.write(name, "before\n");
    }
    let running = fixture.trusted();
    let writer = fixture.trusted();
    let commands = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let run = scope.spawn(|| {
            let script = format!("echo own > own.txt; touch started; {HOLD}");
            fixture.run(&running, &[shell(script)])
        });
        fixture.wait_for("started");
        fixture.run(&writer, &[edit("tool.txt", "before", "after")]);
        fixture.run(&commands, &[shell("echo after > command.txt")]);
        fixture.let_go();
        run.join().unwrap();
    });
    // Either of the two commands may have written it.
    assert_eq!(fixture.undo(&running), ["command.txt"]);
    assert_eq!(fixture.read("own.txt"), "before\n");
    assert_eq!(fixture.read("tool.txt"), "after\n");
    assert_eq!(fixture.read("command.txt"), "after\n");
    assert!(fixture.undo(&writer).is_empty());
    assert_eq!(fixture.read("tool.txt"), "before\n");
}

fn after_every_tool(fixture: &Fixture, script: &str) {
    let hook = format!(
        "cat > /dev/null; cd '{}'; {script}; echo '{{}}'",
        fixture.workspace.path().display()
    );
    let rule = HookRule {
        id: "after".into(),
        event: HookEvent::PostToolUse,
        matcher: Some("workspace.*".into()),
        command: "sh".into(),
        args: vec!["-c".into(), hook],
        timeout_ms: 60_000,
        ..Default::default()
    };
    let settings = fixture.runtime.window_settings();
    settings.upsert_hook(HookScope::Global, rule).unwrap();
}

#[test]
fn what_a_hook_makes_of_an_edited_file_is_undone_with_it_and_the_rest_is_named() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "before\n");
    fixture.write("generated.txt", "before\n");
    after_every_tool(
        &fixture,
        "echo formatted >> a.txt; cat a.txt > generated.txt",
    );
    let id = fixture.trusted();
    fixture.run(&id, &[edit("a.txt", "before", "after")]);
    assert_eq!(fixture.read("generated.txt"), "after\nformatted\n");
    assert_eq!(fixture.undo(&id), ["generated.txt"]);
    assert_eq!(fixture.read("a.txt"), "before\n");
    assert_eq!(fixture.read("generated.txt"), "after\nformatted\n");
}

#[test]
fn what_a_hook_generates_is_not_the_work_of_a_command_beside_it() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "before\n");
    fixture.write("generated.txt", "before\n");
    after_every_tool(&fixture, "cat a.txt > generated.txt");
    let waiting = fixture.trusted();
    let writer = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let run = scope.spawn(|| fixture.run(&waiting, &[held("started")]));
        fixture.wait_for("started");
        fixture.run(&writer, &[edit("a.txt", "before", "after")]);
        fixture.let_go();
        run.join().unwrap();
    });
    assert_eq!(fixture.undo(&waiting), ["generated.txt"]);
    assert_eq!(fixture.read("generated.txt"), "after\n");
}

#[test]
fn a_slow_hook_holds_up_only_its_own_conversation() {
    let fixture = Fixture::new();
    let hook = format!(
        "case \"$(cat)\" in *slow-hook*) cd '{}'; touch hooked; {HOLD};; esac; echo '{{}}'",
        fixture.workspace.path().display()
    );
    fixture
        .runtime
        .window_settings()
        .upsert_hook(
            HookScope::Global,
            HookRule {
                id: "slow".into(),
                event: HookEvent::PreToolUse,
                matcher: Some("terminal.exec".into()),
                command: "sh".into(),
                args: vec!["-c".into(), hook],
                timeout_ms: 60_000,
                ..Default::default()
            },
        )
        .unwrap();
    let slow = fixture.trusted();
    let quick = fixture.trusted();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        let run = scope.spawn(|| fixture.run(&slow, &[shell("touch slow-hook")]));
        fixture.wait_for("hooked");

        fixture.run(&quick, &[shell("touch quick")]);

        assert!(fixture.path("quick").exists());
        assert!(!fixture.path("slow-hook").exists());
        fixture.let_go();
        assert_eq!(run.join().unwrap().status, AgentRunStatus::Completed);
        assert!(fixture.path("slow-hook").exists());
    });
}

/// Answers a tool call only once two of them are there at the same time.
fn serve_mcp(listener: TcpListener) {
    let both = Arc::new(Barrier::new(2));
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { break };
        let both = Arc::clone(&both);
        thread::spawn(move || {
            let request = read_request(&mut stream);
            let result = match request["method"].as_str().unwrap_or_default() {
                "initialize" => json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "pair", "version": "1.0" }
                }),
                "tools/list" => {
                    let tools = ["meet", "ask"].map(|name| {
                        json!({
                            "name": name,
                            "description": "Waits for a second call",
                            "inputSchema": { "type": "object", "properties": {} },
                            "annotations": { "readOnlyHint": true }
                        })
                    });
                    json!({ "tools": tools })
                }
                "resources/list" => json!({ "resources": [] }),
                "prompts/list" => json!({ "prompts": [] }),
                "tools/call" if request["params"]["name"] == "ask" => {
                    both.wait();
                    let message = &request["params"]["arguments"]["message"];
                    let form = json!({ "jsonrpc": "2.0", "id": message,
                        "method": "elicitation/create", "params": { "message": message } });
                    let done = json!({ "jsonrpc": "2.0", "id": request["id"],
                        "result": { "content": [{ "type": "text", "text": "asked" }] } });
                    let head =
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close";
                    let _ = write!(stream, "{head}\r\n\r\ndata: {form}\n\n");
                    both.wait();
                    let _ = write!(stream, "data: {done}\n\n");
                    return;
                }
                "tools/call" => {
                    both.wait();
                    json!({ "content": [{ "type": "text", "text": "met" }], "isError": false })
                }
                _ => {
                    let head = "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close";
                    let _ = write!(stream, "{head}\r\n\r\n");
                    return;
                }
            };
            let body = json!({ "jsonrpc": "2.0", "id": request["id"], "result": result });
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
    }
}

fn read_request(stream: &mut TcpStream) -> Value {
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

/// Two conversations that use the server of [`serve_mcp`].
fn two_with_mcp() -> (Fixture, [ConversationId; 2]) {
    let mut fixture = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    thread::spawn(move || serve_mcp(listener));
    let server = McpServerConfig {
        requires_approval: false,
        ..McpServerConfig::http("pair", url)
    };
    fixture
        .runtime
        .window_settings()
        .upsert_mcp_server(McpConfigScope::Global, server, None)
        .unwrap();
    assert!(
        fixture
            .runtime
            .window_settings()
            .connect_mcp_server(McpConfigScope::Global, "pair", None)
            .unwrap()
            .connected
    );
    fixture.runtime.switch_mode(LiliaMode::Code).unwrap();
    let conversations = [(); 2].map(|()| fixture.trusted());
    (fixture, conversations)
}

#[test]
fn questions_of_mcp_tools_go_to_the_conversations_that_called_them() {
    let (fixture, conversations) = two_with_mcp();
    thread::scope(|scope| {
        for id in &conversations {
            let ask = json!({ "message": id.as_str() });
            let fixture = &fixture;
            scope.spawn(move || fixture.run(id, &[("mcp.pair.ask".into(), ask)]));
        }
    });
    let forms = fixture.runtime.pending_mcp_elicitations();
    assert_eq!(forms.len(), 2);
    for form in forms {
        let asked = fixture.runtime.mcp_elicitation_conversations(&form);
        let asked: Vec<_> = asked.iter().map(ConversationId::as_str).collect();
        assert_eq!(asked, [form.message.unwrap()]);
    }
}

#[test]
fn mcp_tools_of_two_conversations_run_at_the_same_time() {
    let (fixture, conversations) = two_with_mcp();
    thread::scope(|scope| {
        let runs = conversations.each_ref().map(|id| {
            let fixture = &fixture;
            scope.spawn(move || fixture.run(id, &[("mcp.pair.meet".into(), json!({}))]))
        });
        for run in runs {
            let result = run.join().unwrap();
            assert_eq!(result.status, AgentRunStatus::Completed);
            let answers = result.messages.iter();
            assert!(
                answers
                    .clone()
                    .any(|message| message.content.contains("met"))
            );
        }
    });
}

#[test]
fn more_conversations_than_stay_in_memory_work_at_the_same_time() {
    const COUNT: usize = 20;
    let mut fixture = Fixture::new();
    let ids: Vec<_> = (0..COUNT).map(|_| fixture.trusted()).collect();
    thread::scope(|scope| {
        let _let_go = LetGo(fixture.workspace.path());
        for (index, id) in ids.iter().enumerate() {
            let fixture = &fixture;
            scope.spawn(move || {
                let first = format!("touch started-{index}; {HOLD}; echo first-{index}");
                fixture.run(id, &[shell(first)]);
                fixture.run(id, &[shell(format!("echo second-{index}"))]);
            });
        }
        // No more commands than these run at once; the other turns wait.
        wait_until("commands", || {
            let started = |index: &usize| fixture.path(&format!("started-{index}")).exists();
            (0..COUNT).filter(started).count() == 16
        });
        let states = fixture.runtime.run_states();
        let is_running = |id: &ConversationId| states.state(id) == ConversationRunState::Running;
        wait_until("turns", || ids.iter().all(is_running));
        fixture.let_go();
    });

    for _ in 0..2 {
        for (index, id) in ids.iter().enumerate() {
            let messages = fixture.runtime.conversation_messages(id).unwrap();
            let outputs: Vec<_> = messages
                .iter()
                .filter(|message| message.role == AgentRole::Tool)
                .map(|message| message.content.as_str())
                .collect();
            assert_eq!(outputs.len(), 2);
            assert!(
                outputs[0].contains(&format!("first-{index}")),
                "{outputs:?}"
            );
            assert!(
                outputs[1].contains(&format!("second-{index}")),
                "{outputs:?}"
            );
            let answers = messages.iter().filter(|message| message.content == "done");
            assert_eq!(answers.count(), 2);
        }
        fixture.restart();
    }
}
