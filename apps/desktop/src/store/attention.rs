use lilia_contracts::ProductTask;
use lilia_harness::ConversationRunState;
use lilia_product::readiness;
use nana_ui::runtime::view::{Store, StoreList, StorePath};

use super::{
    ConversationRow, ConversationStoreStoreFields, InteractionsStoreStoreFields,
    LiveStreamStoreStoreFields, ProjectPageStoreStoreFields, SessionStoreStoreFields,
    SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReadyTaskRow {
    pub task_id: String,
    pub title: String,
}

/// Tasks the user is to be told about because they no longer wait for others, the latest first.
pub fn ready_task_rows(store: Store<WorkbenchStore>) -> Vec<ReadyTaskRow> {
    let archived_projects = store.shell().archived_project_ids().get();
    store.project_page().tasks().with(|tasks| {
        let mut ready: Vec<&ProductTask> = tasks
            .iter()
            .filter(|task| {
                task.ready_notice
                    && !archived_projects
                        .iter()
                        .any(|id| id == task.project_id.as_str())
                    && readiness(task, tasks).remind
            })
            .collect();
        ready.sort_by_key(|task| std::cmp::Reverse(task.updated_at));
        ready
            .into_iter()
            .map(|task| ReadyTaskRow {
                task_id: task.id.as_str().to_owned(),
                title: task.title.clone(),
            })
            .collect()
    })
}

/// Sessions other than the one on screen that wait for the user, the latest first.
pub fn waiting_conversation_rows(store: Store<WorkbenchStore>) -> Vec<AttentionRow> {
    let shell = store.shell();
    let covered = shell.active_tab().get().is_full_page();
    let on_screen = (!covered).then(|| shell.active_conversation_id().get());
    let archived_conversations = shell.archived_conversation_ids().get();
    let archived_projects = shell.archived_project_ids().get();
    let mut conversations: Vec<ConversationRow> = shell.conversations().get();
    conversations.retain(|conversation| {
        on_screen.as_ref() != Some(&conversation.id)
            && !archived_conversations.contains(&conversation.id)
            && !archived_projects.contains(&conversation.project_id)
    });
    conversations.sort_by_key(|conversation| std::cmp::Reverse(conversation.updated_at_ms));
    conversations
        .into_iter()
        .filter_map(|conversation| {
            let (attention, detail) =
                attention_for(store, &conversation.id, conversation.run_state);
            (attention == ConversationAttention::NeedsYou).then_some(AttentionRow {
                conversation_id: conversation.id,
                title: conversation.title,
                detail,
            })
        })
        .collect()
}
