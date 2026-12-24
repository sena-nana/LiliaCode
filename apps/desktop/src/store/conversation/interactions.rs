use std::collections::BTreeMap;

use lilia_harness::{
    ApprovalAnswer, ApprovalDescription, LiliaTrajectoryView, PendingApproval, PermissionDecision,
    PermissionDecisionKind, extract_command_and_paths_from_args, shown_digest,
};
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
    /// What the approval runs, as shown on the card.
    pub summary: String,
    /// The same in structured form, for whatever decides on parts of it.
    pub input: Option<serde_json::Value>,
    pub version: u64,
    pub task: Option<TaskCard>,
}

/// A change of a task that an agent asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskCard {
    pub hook_note: Option<String>,
    pub shown: ApprovalDescription,
    pub finishes: bool,
    /// What an approval of only the criteria is bound to, when the card offers one.
    pub criteria_only: Option<String>,
}

impl ApprovalRow {
    pub fn from_pending(pending: &PendingApproval) -> Self {
        let request = &pending.request;
        Self {
            session_id: request.session_id.clone(),
            turn_id: request.turn_id.clone(),
            action_id: request.action_id.clone(),
            tool: request.tool.clone(),
            summary: pending.description(),
            input: pending.input.clone(),
            version: request.version,
            task: pending.task.as_ref().map(|task| TaskCard {
                hook_note: pending.hook_note(),
                shown: task.shown.clone(),
                finishes: task.finishes,
                criteria_only: pending.criteria_only_digest(),
            }),
        }
    }

    /// Approves what this row shows and nothing else.
    pub fn approve(&self) -> ApprovalAnswer {
        ApprovalAnswer {
            decision: PermissionDecision {
                session_id: self.session_id.clone(),
                turn_id: self.turn_id.clone(),
                action_id: self.action_id.clone(),
                version: self.version,
                decision: PermissionDecisionKind::Approved,
            },
            shown: Some(self.shown_digest()),
            reason: None,
        }
    }

    /// Whether "approve all" includes this row. A person finishes a task on its own card only.
    pub fn counts_for_approve_all(&self) -> bool {
        lilia_harness::grant_can_last(&self.tool)
    }

    /// Whether a lasting rule may come from this approval.
    pub fn can_always_allow(&self) -> bool {
        lilia_harness::approval_can_become_rule(&self.tool, self.input.as_ref())
    }

    /// Changes whenever the card has to be built anew.
    pub fn card_key(&self) -> String {
        match &self.task {
            Some(_) => format!("{}:{}", self.action_id, self.shown_digest()),
            None => self.action_id.clone(),
        }
    }

    pub fn shown_digest(&self) -> String {
        shown_digest(self.input.as_ref(), &self.summary)
    }

    /// The command and the path that a lasting rule for this call can cover.
    pub fn rule_subject(&self) -> String {
        let Some(input) = &self.input else {
            return self.summary.clone();
        };
        let (command, paths) = extract_command_and_paths_from_args(input);
        serde_json::json!({ "command": command, "path": paths.first() }).to_string()
    }
}

pub fn approval_rows_from_view(view: &LiliaTrajectoryView) -> Vec<ApprovalRow> {
    view.pending_approvals
        .iter()
        .map(ApprovalRow::from_pending)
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

#[cfg(test)]
mod tests {
    use lilia_harness::PendingApproval;
    use serde_json::json;

    use super::ApprovalRow;
    use crate::app::turn::extract_approval_rule_scope;

    #[test]
    fn a_lasting_rule_covers_the_input_that_the_card_shows() {
        let scope_of = |tool: &str, input: serde_json::Value| {
            let pending: PendingApproval = serde_json::from_value(json!({
                "session_id": "s", "turn_id": "t", "action_id": "a", "version": 1,
                "tool": tool, "side_effect": "workspace_write", "summary": "Allow this action",
                "input": input, "changed_by_hook": true,
            }))
            .unwrap();
            let row = ApprovalRow::from_pending(&pending);
            assert!(row.summary.contains("内容已由钩子修改"));
            assert_eq!(row.approve().shown, Some(pending.digest()));
            extract_approval_rule_scope(tool, &row.rule_subject(), None)
        };
        let exec = json!({ "program": "cargo", "args": ["test", "-p", "app"] });
        assert_eq!(
            scope_of("terminal.exec", exec),
            (Some("cargo test".into()), None)
        );
        let spaced = json!({ "program": "/my tools/run", "args": ["x"] });
        assert_eq!(
            scope_of("terminal.exec", spaced),
            (Some("'/my tools/run'".into()), None)
        );
        let write = json!({ "content": "see /etc/hosts", "path": "src/a.txt" });
        let (command, path) = scope_of("workspace.write_file", write);
        assert_eq!(command, None);
        assert!(path.unwrap().starts_with("src/"));
    }
}
