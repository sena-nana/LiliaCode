use lilia_harness::ConversationRunState;
use nana_ui::runtime::view::{Store, StoreList, StorePath};

use super::{
    ConversationRow, ConversationStoreStoreFields, InteractionsStoreStoreFields,
    LiveStreamStoreStoreFields, SessionStoreStoreFields, SettingsStoreStoreFields,
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};

/// What a session currently asks of the user, most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConversationAttention {
    /// An approval, question, plan or MCP form is waiting for an answer.
    NeedsYou,
    Running,
    /// Finished while another session was open.
    Unread,
    /// The last run failed or was cut off; nothing is waiting for an answer.
    Stalled,
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AttentionRow {
    pub conversation_id: String,
    pub title: String,
    pub attention: ConversationAttention,
    pub detail: String,
}

fn pending_detail(store: Store<WorkbenchStore>, conversation_id: &str) -> Option<String> {
    let shell = store.shell();
    if let Some(row) = shell
        .global_pending_interactions()
        .get()
        .into_iter()
        .find(|row| row.conversation_id == conversation_id)
    {
        return Some(row.kind_label);
    }
    if store
        .conversation()
        .session()
        .subagent_approvals()
        .get()
        .iter()
        .any(|row| row.conversation_id == conversation_id)
    {
        return Some(String::from("待批准"));
    }
    let is_active = shell.active_conversation_id().get() == conversation_id;
    let interactions = store.conversation().interactions();
    if is_active
        && (!interactions.approvals().is_empty()
            || !interactions.pending_ask_users().is_empty()
            || !interactions.pending_plan_reviews().is_empty())
    {
        return Some(String::from("待处理"));
    }
    store
        .settings()
        .mcp_elicitations()
        .get()
        .iter()
        .any(|row| {
            row.target_conversation_id == conversation_id
                || (row.target_conversation_id.is_empty() && is_active)
        })
        .then(|| String::from("待填写"))
}

fn attention_for(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
    run_state: ConversationRunState,
) -> (ConversationAttention, String) {
    if let Some(detail) = pending_detail(store, conversation_id) {
        return (ConversationAttention::NeedsYou, detail);
    }
    let live = store.conversation().live();
    if run_state == ConversationRunState::Running
        || live
            .generating_conversation_ids()
            .get()
            .iter()
            .any(|id| id == conversation_id)
    {
        return (ConversationAttention::Running, String::from("运行中"));
    }
    if live
        .unread_conversation_ids()
        .get()
        .iter()
        .any(|id| id == conversation_id)
    {
        return (ConversationAttention::Unread, String::from("有新回复"));
    }
    if matches!(
        run_state,
        ConversationRunState::WaitingUser | ConversationRunState::Failed
    ) {
        return (ConversationAttention::Stalled, String::from("已中断"));
    }
    (ConversationAttention::Idle, String::new())
}

/// Tracked: re-evaluates when any signal that feeds the session's state changes.
pub fn conversation_attention(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
    run_state: ConversationRunState,
) -> ConversationAttention {
    attention_for(store, conversation_id, run_state).0
}

/// Sessions other than the open one that wait for the user, are running, or have an unseen
/// reply, most urgent first.
pub fn background_attention_rows(store: Store<WorkbenchStore>) -> Vec<AttentionRow> {
    let shell = store.shell();
    let active = shell.active_conversation_id().get();
    let archived_conversations = shell.archived_conversation_ids().get();
    let archived_projects = shell.archived_project_ids().get();
    let mut conversations: Vec<ConversationRow> = shell.conversations().get();
    conversations.retain(|conversation| {
        conversation.id != active
            && !archived_conversations.contains(&conversation.id)
            && !archived_projects.contains(&conversation.project_id)
    });
    conversations.sort_by_key(|conversation| std::cmp::Reverse(conversation.updated_at_ms));
    let mut rows: Vec<AttentionRow> = conversations
        .into_iter()
        .filter_map(|conversation| {
            let (attention, detail) =
                attention_for(store, &conversation.id, conversation.run_state);
            (attention <= ConversationAttention::Unread).then_some(AttentionRow {
                conversation_id: conversation.id,
                title: conversation.title,
                attention,
                detail,
            })
        })
        .collect();
    rows.sort_by_key(|row| row.attention);
    rows
}
