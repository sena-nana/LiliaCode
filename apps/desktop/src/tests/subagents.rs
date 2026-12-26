//! 回合结束后仍在工作的子代理。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lilia_contracts::ConversationId;
use lilia_harness::LiliaPermissionMode;
use mutsuki_agent_contracts::{AgentRole, ProtocolError, ProtocolErrorClass};
use nana_ui::runtime::view::StorePath;
use nana_ui_platform::WindowId;
use serde_json::json;

use super::found_messages::Running;
use super::replace_answers::{Conversation, run};
use super::support::{text, tool_call};
use crate::messages::{ConversationMsg, SubagentApprovalChoice};
use crate::store::{
    ConversationStoreStoreFields, LiveStreamStoreStoreFields, SessionStoreStoreFields,
    SubagentApprovalRow, WorkbenchStoreStoreFields,
};

const MAIN: WindowId = WindowId::PRIMARY;

fn asked(running: &Running) -> Vec<SubagentApprovalRow> {
    let session = running.store(MAIN).conversation().session();
    session.subagent_approvals().get_untracked()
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
        let is_child = serde_json::to_string(messages)
            .unwrap()
            .contains("child subagent");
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
        Err(ProtocolError {
            code: "agent.adapter.http_status".into(),
            class: ProtocolErrorClass::Authentication,
            message: "http 401 unauthorized".into(),
            retry_after_ms: None,
        })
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
