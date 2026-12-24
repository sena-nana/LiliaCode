//! What the overview of a project shows and what it follows.

use lilia_contracts::{ConversationId, LocalDate};
use lilia_harness::{ProjectUsage, UsageRange, attention_line};
use lilia_product::{Attention, AttentionReason, AttentionSubject, ProjectOverview, RunFailure};
use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::{
    ConversationRow, ConversationStoreStoreFields, GlobalPendingInteractionRow, ProjectPageView,
    SessionStoreStoreFields, SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, project_page::ProjectPageStoreStoreFields,
    project_view, today,
};

/// The answer to a question about `of`. `None` if it could not be read.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer<K, T> {
    pub of: K,
    pub found: Option<T>,
}

impl<K: PartialEq, T> Answer<K, T> {
    /// What was known before stays if it cannot be read again.
    pub fn replace(shown: &mut Option<Self>, new: Self) {
        let known = shown
            .as_ref()
            .is_some_and(|shown| shown.of == new.of && shown.found.is_some());
        if new.found.is_some() || !known {
            *shown = Some(new);
        }
    }

    /// Whether the answer to `of` is there, and whether it could be read.
    pub fn state(shown: Option<&Self>, of: &K) -> ReadState {
        match shown.filter(|shown| shown.of == *of) {
            None => ReadState::Reading,
            Some(Self { found: None, .. }) => ReadState::Failed,
            Some(_) => ReadState::Known,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadState {
    Reading,
    Failed,
    Known,
}

pub type OverviewAnswer = Answer<String, ProjectOverview>;
pub type UsageAnswer = Answer<(String, UsageRange), ProjectUsage>;

/// What the overview follows besides tasks and milestones.
#[derive(Clone, Debug, PartialEq)]
pub struct OverviewInputs {
    project: String,
    today: LocalDate,
    conversations: Vec<ConversationRow>,
    waiting: Vec<GlobalPendingInteractionRow>,
    asked: Vec<Attention>,
}

pub fn overview_inputs(store: Store<WorkbenchStore>) -> OverviewInputs {
    let conversations = conversations_of_project(store);
    let is_own = |id: &str| conversations.iter().any(|row| row.id == id);
    let mut waiting = store.shell().global_pending_interactions().get();
    waiting.retain(|row| is_own(&row.conversation_id));
    OverviewInputs {
        project: store.project_page().project_id().get(),
        today: today(store),
        waiting,
        asked: asked_elsewhere(store),
        conversations,
    }
}

/// Without archived ones.
fn conversations_of_project(store: Store<WorkbenchStore>) -> Vec<ConversationRow> {
    let project = store.project_page().project_id().get();
    let archived = store.shell().archived_conversation_ids().get();
    let mut rows = store.shell().conversations().get();
    rows.retain(|row| row.project_id == project && !archived.contains(&row.id));
    rows
}

/// The conversations of the project that wait for an answer to a subagent or an MCP server.
pub fn asked_elsewhere(store: Store<WorkbenchStore>) -> Vec<Attention> {
    let approvals = store.conversation().session().subagent_approvals().get();
    let forms = store.settings().mcp_elicitations().get();
    let active = store.shell().active_conversation_id().get();
    let mut asked = Vec::new();
    for row in conversations_of_project(store) {
        let mut own = approvals
            .iter()
            .filter(|approval| approval.conversation_id == row.id);
        let form = || {
            forms
                .iter()
                .find(|form| match form.target_conversation_id.as_str() {
                    "" => row.id == active,
                    target => row.id == target,
                })
        };
        let (reason, since) = if let Some(first) = own.next() {
            let approval = AttentionReason::Approval {
                tool: first.tool.clone(),
                text: attention_line(&first.detail),
                more: own.count(),
            };
            (approval, row.updated_at_ms)
        } else if let Some(form) = form() {
            let since = i64::try_from(form.received_at_ms).unwrap_or(row.updated_at_ms);
            (
                AttentionReason::Question(attention_line(&form.message)),
                since,
            )
        } else {
            continue;
        };
        let Ok(id) = ConversationId::new(&row.id) else {
            continue;
        };
        asked.push(Attention {
            subject: AttentionSubject::Conversation(id),
            title: row.title,
            reason,
            since: Some(since),
        });
    }
    asked
}

/// Whether the window shows the overview of a project.
pub fn overview_on_screen(store: Store<WorkbenchStore>) -> bool {
    untrack(|| {
        store.shell().active_tab().get() == WorkbenchTab::Tasks
            && project_view(store) == ProjectPageView::Overview
    })
}

/// What kind of error ended a run, if there are words for it.
pub fn failure_kind_label(code: &str) -> Option<&'static str> {
    if code.starts_with("agent.adapter.") {
        Some("模型请求失败")
    } else if code.starts_with("agent.credential.") {
        Some("凭据配置错误")
    } else {
        None
    }
}

pub fn failure_text(failure: &RunFailure) -> &str {
    failure_kind_label(&failure.code).unwrap_or(&failure.message)
}
