use lilia_harness::ConversationRunState;
use nana_ui::runtime::view::{Store, StoreList, StorePath};

use super::{
    ConversationStoreStoreFields, InteractionsStoreStoreFields, LiveStreamStoreStoreFields,
    SessionStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields, TaskRow,
    WorkbenchStore, WorkbenchStoreStoreFields,
};

/// What a session currently asks of the user, most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TaskAttention {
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
    pub task_id: String,
    pub title: String,
    pub attention: TaskAttention,
    pub detail: String,
}

fn pending_detail(store: Store<WorkbenchStore>, task_id: &str) -> Option<String> {
    let shell = store.shell();
    if let Some(row) = shell
        .global_pending_interactions()
        .get()
        .into_iter()
        .find(|row| row.task_id == task_id)
    {
        return Some(row.kind_label);
    }
    if store
        .conversation()
        .session()
        .subagent_approvals()
        .get()
        .iter()
        .any(|row| row.task_id == task_id)
    {
        return Some(String::from("待批准"));
    }
    let is_active = shell.active_task_id().get() == task_id;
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
        .any(|row| row.target_task_id == task_id || (row.target_task_id.is_empty() && is_active))
        .then(|| String::from("待填写"))
}

fn attention_for(
    store: Store<WorkbenchStore>,
    task_id: &str,
    run_state: ConversationRunState,
) -> (TaskAttention, String) {
    if let Some(detail) = pending_detail(store, task_id) {
        return (TaskAttention::NeedsYou, detail);
    }
    let live = store.conversation().live();
    if run_state == ConversationRunState::Running
        || live
            .generating_task_ids()
            .get()
            .iter()
            .any(|id| id == task_id)
    {
        return (TaskAttention::Running, String::from("运行中"));
    }
    if live.unread_task_ids().get().iter().any(|id| id == task_id) {
        return (TaskAttention::Unread, String::from("有新回复"));
    }
    if matches!(
        run_state,
        ConversationRunState::WaitingUser | ConversationRunState::Failed
    ) {
        return (TaskAttention::Stalled, String::from("已中断"));
    }
    (TaskAttention::Idle, String::new())
}

/// Tracked: re-evaluates when any signal that feeds the session's state changes.
pub fn task_attention(
    store: Store<WorkbenchStore>,
    task_id: &str,
    run_state: ConversationRunState,
) -> TaskAttention {
    attention_for(store, task_id, run_state).0
}

/// Sessions other than the open one that wait for the user, are running, or have an unseen
/// reply, most urgent first.
pub fn background_attention_rows(store: Store<WorkbenchStore>) -> Vec<AttentionRow> {
    let shell = store.shell();
    let active = shell.active_task_id().get();
    let archived_tasks = shell.archived_task_ids().get();
    let archived_projects = shell.archived_project_ids().get();
    let mut tasks: Vec<TaskRow> = shell.tasks().get();
    tasks.retain(|task| {
        task.id != active
            && !archived_tasks.contains(&task.id)
            && !archived_projects.contains(&task.project_id)
    });
    tasks.sort_by_key(|task| std::cmp::Reverse(task.updated_at_ms));
    let mut rows: Vec<AttentionRow> = tasks
        .into_iter()
        .filter_map(|task| {
            let (attention, detail) = attention_for(store, &task.id, task.run_state);
            (attention <= TaskAttention::Unread).then_some(AttentionRow {
                task_id: task.id,
                title: task.title,
                attention,
                detail,
            })
        })
        .collect();
    rows.sort_by_key(|row| row.attention);
    rows
}
