use lilia_harness::{LiliaMode, TodoItem, TodoStatus};
use nana_ui::runtime::view::{Store, StorePath};

use super::{ComposerStoreStoreFields, ConversationStoreStoreFields};
use crate::store::{WorkbenchStore, WorkbenchStoreStoreFields, agent_label, mode_label_zh};

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AgentProcessRow {
    pub process_id: String,
    pub title: String,
    pub running: bool,
    pub stopped: bool,
    pub exit_code: Option<i32>,
    pub output: String,
}

/// A tool call that a subagent of `conversation_id` may not run before the user agrees.
#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentApprovalRow {
    pub id: u64,
    pub conversation_id: String,
    pub tool: String,
    pub detail: String,
}

/// What the agent is working through in one session, as last reported by the harness.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionActivity {
    pub conversation_id: String,
    pub todos: Vec<TodoItem>,
    pub processes: Vec<AgentProcessRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SessionStore {
    pub mode_override: Option<String>,
    pub cost_limit_cents: Option<u64>,
    pub todos: Vec<TodoItem>,
    pub todos_expanded: bool,
    pub processes: Vec<AgentProcessRow>,
    pub subagent_approvals: Vec<SubagentApprovalRow>,
}

impl SessionStore {
    pub fn initial() -> Self {
        Self {
            mode_override: None,
            cost_limit_cents: None,
            todos: Vec::new(),
            todos_expanded: false,
            processes: Vec::new(),
            subagent_approvals: Vec::new(),
        }
    }
}

/// How the open session runs: in a built-in mode or with a custom profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectiveMode {
    Builtin(String),
    Profile(String),
}

impl EffectiveMode {
    /// Tracked.
    pub fn label(&self, store: Store<WorkbenchStore>) -> String {
        match self {
            Self::Builtin(mode) => mode_label_zh(mode).to_owned(),
            Self::Profile(name) => agent_label(store, name),
        }
    }

    pub fn is_builtin(&self, mode: LiliaMode) -> bool {
        matches!(self, Self::Builtin(key) if key == mode.as_str())
    }

    pub fn is_profile(&self, name: &str) -> bool {
        matches!(self, Self::Profile(active) if active == name)
    }
}

/// Tracked. The session's own mode wins over the app-wide mode or profile.
pub fn effective_mode(store: Store<WorkbenchStore>) -> EffectiveMode {
    let conversation = store.conversation();
    if let Some(mode) = conversation.session().mode_override().get() {
        return EffectiveMode::Builtin(mode);
    }
    let profile = conversation.composer().active_profile_name().get();
    if profile.is_empty() {
        EffectiveMode::Builtin(conversation.composer().active_mode().get())
    } else {
        EffectiveMode::Profile(profile)
    }
}

pub fn todo_progress(todos: &[TodoItem]) -> (usize, usize) {
    let done = todos
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    (done, todos.len())
}
