//! 回合结束后仍在工作的子代理。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::LiliaPermissionMode;
use mutsuki_agent_contracts::{AgentRole, ModelGenerateRequest, ProtocolError, ProtocolErrorClass};
use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{Activate, IconButton};
use nana_ui_platform::WindowId;
use serde_json::json;

use super::desk::Desk;
use super::found_messages::Running;
use super::project_commands::texts;
use super::replace_answers::{Conversation, run};
use super::support::{ScriptedAdapter, text, tool_call};
use crate::messages::{CodingMsg, ConversationMsg, SettingsMsg, ShellMsg, SubagentApprovalChoice};
use crate::store::{
    ConversationStoreStoreFields, LiveStreamStoreStoreFields, SessionStoreStoreFields,
    SettingsSection, SubagentApprovalRow, SubagentRow, SubagentsStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids;

const MAIN: WindowId = WindowId::PRIMARY;

fn asked(running: &Running) -> Vec<SubagentApprovalRow> {
    let session = running.store(MAIN).conversation().session();
    session.subagent_approvals().get_untracked()
}

fn is_child(request: &ModelGenerateRequest) -> bool {
    serde_json::to_string(&request.request.messages)
        .unwrap()
        .contains("child subagent")
}

fn unauthorized() -> ProtocolError {
    ProtocolError {
        code: "agent.adapter.http_status".into(),
        class: ProtocolErrorClass::Authentication,
        message: "http 401 unauthorized".into(),
        retry_after_ms: None,
    }
}

/// A turn whose only subagent failed, with the list of subagents open.
fn with_a_failed_subagent() -> (Conversation, SubagentRow) {
    let mut conversation = Conversation::open(Vec::new());
    let mut child_requests = 0;
    conversation.adapter.set_script(move |request| {
        if is_child(request) {
            child_requests += 1;
            return match child_requests {
                1 => tool_call("look", "workspace.list_dir", json!({ "path": "." })),
                2 => Err(unauthorized()),
                _ => text("做完了"),
            };
        }
        match request.request.messages.last().unwrap().role {
            AgentRole::User => {
                let input = json!({ "prompt": "work", "title": "整理旧调用方" });
                tool_call("spawn", "subagent.spawn", input)
            }
            _ => text("完成"),
        }
    });
    conversation.dispatch(ConversationMsg::DraftPromptChanged("派一个子代理".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    let running = &mut conversation.running;
    running.send(MAIN, ShellMsg::SelectTab(WorkbenchTab::Subagents));
    running.turn_until("the subagent failed", |running| {
        listed(running).iter().any(|row| row.status == "failed")
    });
    let row = listed(running).remove(0);
    (conversation, row)
}

fn listed(running: &Running) -> Vec<SubagentRow> {
    listed_in(running, MAIN)
}

fn listed_in(running: &Running, window: WindowId) -> Vec<SubagentRow> {
    let subagents = running.store(window).tools().subagents();
    subagents.subagents().get_untracked()
}

#[test]
fn the_user_lets_a_failed_subagent_go_on() {
    let (mut conversation, row) = with_a_failed_subagent();
    assert_eq!(row.name, "整理旧调用方");
    let id = row.subagent_id;
    let running = &mut conversation.running;
    running.turn_until("the turn ended", |running| {
        let live = running.store(MAIN).conversation().live();
        live.generating_conversation_ids()
            .get_untracked()
            .is_empty()
    });
    running.turn_until("it may go on", |running| {
        running.is_mounted(MAIN, &target_ids::subagent_continue_target_id(&id))
    });
    running.send(MAIN, CodingMsg::AskToContinueSubagent(id.clone()));
    assert!(running.is_mounted(MAIN, target_ids::SUBAGENT_CONTINUE_CONFIRM));

    running.send(MAIN, CodingMsg::ContinueSubagent(id.clone()));

    running.turn_until("it is done", |running| {
        listed(running)[0].status == "completed"
    });
    assert!(!running.is_mounted(MAIN, target_ids::SUBAGENT_CONTINUE_CONFIRM));
    assert!(!running.is_mounted(MAIN, &target_ids::subagent_continue_target_id(&id)));
}

#[test]
fn a_subagent_that_asks_after_its_turn_ended_is_shown() {
    let mut conversation = Conversation::open(Vec::new());
    let id = ConversationId::new(&conversation.id).unwrap();
    let harness = conversation
        .running
        .host
        .program()
        .state
        .inner
        .harness_arc();
    harness
        .read()
        .unwrap()
        .set_conversation_lilia_permission_mode(&id, LiliaPermissionMode::Ask)
        .unwrap();
    let may_ask = Arc::new(AtomicBool::new(false));
    let asks = Arc::clone(&may_ask);
    let mut has_asked = false;
    conversation.adapter.set_script(move |request| {
        let messages = &request.request.messages;
        let is_child = is_child(request);
        if is_child && !asks.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
            return tool_call("look", "workspace.list_dir", json!({ "path": "." }));
        }
        if is_child {
            return match std::mem::replace(&mut has_asked, true) {
                false => run("touch made.txt"),
                true => text("完成"),
            };
        }
        if messages.last().unwrap().role == AgentRole::User {
            let input = json!({ "prompt": "work", "role": "implementer", "background": true });
            return tool_call("spawn", "subagent.spawn", input);
        }
        Err(unauthorized())
    });
    conversation.dispatch(ConversationMsg::DraftPromptChanged("派一个子代理".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    let is_running = |running: &Running| {
        let live = running.store(MAIN).conversation().live();
        let runs = live.generating_conversation_ids().get_untracked();
        !runs.is_empty()
    };
    let running = &mut conversation.running;
    running.turn_until("the turn runs", is_running);
    running.turn_until("the turn ended", |running| !is_running(running));
    assert!(harness.read().unwrap().has_working_subagent(&id));
    running.turn_for(Duration::from_millis(1500));

    may_ask.store(true, Ordering::SeqCst);

    running.turn_until("the request is shown", |running| !asked(running).is_empty());
    let request = asked(running).remove(0);
    assert_eq!(request.conversation_id, id.as_str());
    let choice = SubagentApprovalChoice::AllowOnce;
    conversation.dispatch(ConversationMsg::DecideSubagentApproval {
        id: request.id,
        choice,
    });
    let made = conversation.root.join("made.txt");
    conversation
        .running
        .turn_until("the command ran", |_| made.exists());
}

#[test]
fn another_window_hears_of_a_continued_subagent() {
    let (mut conversation, row) = with_a_failed_subagent();
    let id = row.subagent_id;
    let chat = conversation.id.clone();
    let running = &mut conversation.running;
    running.turn_until("it may go on", |running| {
        running.is_mounted(MAIN, &target_ids::subagent_continue_target_id(&id))
    });
    let other = running.open_window(&chat);
    running.turn_until("the other shows it", |running| {
        listed_in(running, other)
            .iter()
            .any(SubagentRow::can_continue)
    });

    running.send(other, CodingMsg::ContinueSubagent(id));

    for window in [other, MAIN] {
        running.turn_until("it is done", |running| {
            listed_in(running, window)[0].status == "completed"
        });
    }
}

#[test]
fn each_window_continues_a_subagent() {
    let mut conversation = Conversation::open(Vec::new());
    let mut answers = 0;
    conversation.adapter.set_script(move |request| {
        if is_child(request) {
            return Err(unauthorized());
        }
        answers += 1;
        match answers {
            1 | 2 => tool_call(
                &format!("spawn{answers}"),
                "subagent.spawn",
                json!({ "prompt": "work", "title": format!("任务{answers}") }),
            ),
            _ => text("完成"),
        }
    });
    conversation.dispatch(ConversationMsg::DraftPromptChanged("派两个".into()));
    conversation.dispatch(ConversationMsg::SubmitPrompt);
    let chat = conversation.id.clone();
    let running = &mut conversation.running;
    running.turn_until("both may go on", |running| {
        let rows = listed(running);
        rows.len() == 2 && rows.iter().all(SubagentRow::can_continue)
    });
    let may_end = Arc::new(AtomicBool::new(false));
    let ends = Arc::clone(&may_end);
    conversation.adapter.set_script(move |_| {
        while !ends.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
        text("做完了")
    });
    let other = running.open_window(&chat);
    let of = |running: &Running, window| {
        let rows = listed_in(running, window).into_iter();
        rows.map(|row| row.status).collect::<Vec<_>>()
    };
    for (window, row) in [MAIN, other].into_iter().zip(listed(running)) {
        let id = row.subagent_id;
        running.send(window, CodingMsg::ContinueSubagent(id.clone()));
        running.turn_until("it works", |running| {
            let mut rows = listed_in(running, window).into_iter();
            rows.any(|row| row.subagent_id == id && row.status == "running")
        });
    }

    may_end.store(true, Ordering::SeqCst);

    for window in [MAIN, other] {
        running.turn_until("both are done", |running| {
            of(running, window) == ["completed", "completed"]
        });
    }
}

#[test]
fn the_settings_show_what_an_agent_may_do_and_read_its_file_again() {
    let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let mut desk = Desk::open(dirs.0.path(), dirs.1.path(), &adapter);
    let file = dirs.0.path().join("agents/checker.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let write = |description: &str, tools: &[String]| {
        let tools = tools.join(", ");
        let content = format!(
            "---\nname: checker\ndescription: {description}\ntools: {tools}\n---\nCheck it.\n"
        );
        std::fs::write(&file, content).unwrap();
    };
    let missing: Vec<_> = (10..40).map(|at| format!("missing{at}")).collect();
    write("看命名", &missing);
    desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
    let section = SettingsMsg::SelectSettingsSection(SettingsSection::Capabilities);
    desk.send(section);
    desk.send(SettingsMsg::SetCapabilitiesSubtab("agents"));
    assert!(texts(&desk).contains("看命名"));
    assert!(!texts(&desk).contains("missing10"));

    let toggle = target_ids::agent_toggle_target_id(&file.display().to_string());
    desk.emit::<IconButton, _>(&toggle, Activate);
    let shown = texts(&desk);
    assert!(shown.contains("missing10") && !shown.contains("missing39"));
    desk.press(target_ids::SETTINGS_AGENT_ALL_TOOLS);
    assert!(texts(&desk).contains("missing39"));

    write("看重复", &[]);
    desk.press(target_ids::PLUGINS_REFRESH);
    let shown = texts(&desk);
    assert!(shown.contains("看重复") && !shown.contains("missing39"));
}

#[test]
fn the_selected_page_of_the_settings_is_in_view_in_a_narrow_window() {
    let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let mut desk = Desk::open(dirs.0.path(), dirs.1.path(), &adapter);
    desk.send(ShellMsg::SelectTab(WorkbenchTab::Settings));
    let section = SettingsMsg::SelectSettingsSection(SettingsSection::Capabilities);
    desk.send(section);
    desk.send(SettingsMsg::SetCapabilitiesSubtab("agents"));
    desk.layout();
    let [first, last] = [
        target_ids::SETTINGS_CAPABILITIES_SUBTAB_MCP,
        target_ids::SETTINGS_CAPABILITIES_SUBTAB_AGENTS,
    ];
    desk.viewport.width = 560;
    desk.layout();
    desk.layout();
    assert!(!desk.is_in_row(first) && desk.is_in_row(last));

    desk.send(SettingsMsg::SetCapabilitiesSubtab("mcp"));
    desk.layout();
    assert_eq!((desk.is_in_row(first), desk.is_in_row(last)), (true, false));
}
