use std::collections::BTreeMap;

use lilia_harness::{LiliaTrajectoryView, PermissionRequest};
use nana_ui::runtime::view::Store;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserOptionRow {
    pub label: String,
    pub description: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserQuestionRow {
    pub id: String,
    pub question: String,
    pub options: Vec<AskUserOptionRow>,
    pub multi_select: bool,
    pub allow_free_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserCardRow {
    pub session_id: String,
    pub turn_id: String,
    pub version: u64,
    pub interaction_id: String,
    pub prompt: String,
    pub questions: Vec<AskUserQuestionRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PlanStepRow {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PlanReviewCardRow {
    pub session_id: String,
    pub turn_id: String,
    pub version: u64,
    pub interaction_id: String,
    pub title: String,
    pub summary: String,
    pub plan_markdown: String,
    pub steps: Vec<PlanStepRow>,
    pub risks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ApprovalRow {
    pub session_id: String,
    pub turn_id: String,
    pub action_id: String,
    pub tool: String,
    pub summary: String,
    pub version: u64,
}

impl ApprovalRow {
    pub fn from_request(request: &PermissionRequest) -> Self {
        Self {
            session_id: request.session_id.clone(),
            turn_id: request.turn_id.clone(),
            action_id: request.action_id.clone(),
            tool: request.tool.clone(),
            summary: request.summary.clone(),
            version: request.version,
        }
    }
}

pub fn approval_rows_from_view(view: &LiliaTrajectoryView) -> Vec<ApprovalRow> {
    view.pending_approvals
        .iter()
        .map(ApprovalRow::from_request)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct InteractionsStore {
    pub approvals: Vec<ApprovalRow>,
    pub pending_approval_count: usize,
    pub approval_rejection_reasons: BTreeMap<String, String>,
    pub pending_ask_users: Vec<AskUserCardRow>,
    pub ask_user_selected: Vec<String>,
    pub ask_user_free_texts: BTreeMap<String, String>,
    pub pending_plan_reviews: Vec<PlanReviewCardRow>,
    pub plan_revision_feedbacks: BTreeMap<String, String>,
}

impl InteractionsStore {
    pub fn initial() -> Self {
        Self {
            approvals: Vec::new(),
            pending_approval_count: 0,
            approval_rejection_reasons: BTreeMap::new(),
            pending_ask_users: Vec::new(),
            ask_user_selected: Vec::new(),
            ask_user_free_texts: BTreeMap::new(),
            pending_plan_reviews: Vec::new(),
            plan_revision_feedbacks: BTreeMap::new(),
        }
    }
}
