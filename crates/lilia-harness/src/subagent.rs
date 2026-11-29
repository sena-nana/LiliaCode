use std::collections::BTreeMap;

use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, DelegationBudget, DelegationScope, SubAgentRunStatus,
};
use serde::{Deserialize, Serialize};

/// UI-friendly projection of a delegated child agent run observed in session events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentNode {
    pub subagent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_event_id: Option<String>,
    pub status: SubAgentRunStatus,
    pub summary: String,
    pub event_count: usize,
}

impl SubagentNode {
    pub const fn status_label(&self) -> &'static str {
        match self.status {
            SubAgentRunStatus::Queued => "queued",
            SubAgentRunStatus::Running => "running",
            SubAgentRunStatus::Completed => "completed",
            SubAgentRunStatus::Failed => "failed",
            SubAgentRunStatus::Cancelled => "cancelled",
        }
    }
}

/// Aggregates `AgentEvent::SubAgentStatus` events into deterministic [`SubagentNode`] entries.
pub fn project_subagent_tree(events: &[AgentEventEnvelope]) -> Vec<SubagentNode> {
    let mut nodes: Vec<SubagentNode> = Vec::new();
    let mut index_by_id: BTreeMap<String, usize> = BTreeMap::new();

    for envelope in events {
        let AgentEvent::SubAgentStatus { status, .. } = &envelope.event else {
            continue;
        };
        if let Some(&idx) = index_by_id.get(&status.child_run_id) {
            let node = &mut nodes[idx];
            node.event_count += 1;
            node.status = status.status.clone();
            if !status.summary.trim().is_empty() {
                node.summary = status.summary.clone();
            }
            if node.parent_event_id.is_none() {
                node.parent_event_id = envelope.meta.parent_event_id.clone();
            }
        } else {
            let idx = nodes.len();
            index_by_id.insert(status.child_run_id.clone(), idx);
            nodes.push(SubagentNode {
                subagent_id: status.child_run_id.clone(),
                parent_event_id: envelope.meta.parent_event_id.clone(),
                status: status.status.clone(),
                summary: status.summary.clone(),
                event_count: 1,
            });
        }
    }

    nodes
}

/// Computes effective child delegation policy by intersecting parent and child budgets/scopes
/// using Mutsuki's [`DelegationBudget::intersect`] and [`DelegationScope::intersect`].
pub fn intersect_delegation_policy(
    parent_budget: &DelegationBudget,
    child_budget: &DelegationBudget,
    parent_scope: &DelegationScope,
    requested_scope: &DelegationScope,
) -> (DelegationBudget, DelegationScope) {
    (
        parent_budget.intersect(child_budget),
        parent_scope.intersect(requested_scope),
    )
}

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::{AgentEventMeta, SubAgentStatusUpdate};

    use super::*;

    #[test]
    fn subagent_tree_projects_status_updates_and_event_counts() {
        let mut e1 = AgentEventEnvelope {
            session_id: "s1".into(),
            sequence: 1,
            meta: AgentEventMeta::new("ev-1", "subagent queued"),
            event: AgentEvent::SubAgentStatus {
                turn_id: "t1".into(),
                status: SubAgentStatusUpdate {
                    child_run_id: "child-a".into(),
                    status: SubAgentRunStatus::Queued,
                    summary: "queued reviewer".into(),
                    details: None,
                },
            },
        };
        e1.meta.parent_event_id = Some("ev-parent-1".into());

        let e2 = AgentEventEnvelope {
            session_id: "s1".into(),
            sequence: 2,
            meta: AgentEventMeta::new("ev-2", "subagent completed"),
            event: AgentEvent::SubAgentStatus {
                turn_id: "t1".into(),
                status: SubAgentStatusUpdate {
                    child_run_id: "child-a".into(),
                    status: SubAgentRunStatus::Completed,
                    summary: "review complete".into(),
                    details: None,
                },
            },
        };

        let mut e3 = AgentEventEnvelope {
            session_id: "s1".into(),
            sequence: 3,
            meta: AgentEventMeta::new("ev-3", "subagent running"),
            event: AgentEvent::SubAgentStatus {
                turn_id: "t1".into(),
                status: SubAgentStatusUpdate {
                    child_run_id: "child-b".into(),
                    status: SubAgentRunStatus::Running,
                    summary: "indexing symbols".into(),
                    details: None,
                },
            },
        };
        e3.meta.parent_event_id = Some("ev-parent-2".into());

        let tree = project_subagent_tree(&[e1, e2, e3]);
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].subagent_id, "child-a");
        assert_eq!(tree[0].parent_event_id.as_deref(), Some("ev-parent-1"));
        assert_eq!(tree[0].status, SubAgentRunStatus::Completed);
        assert_eq!(tree[0].summary, "review complete");
        assert_eq!(tree[0].event_count, 2);

        assert_eq!(tree[1].subagent_id, "child-b");
        assert_eq!(tree[1].status, SubAgentRunStatus::Running);
        assert_eq!(tree[1].event_count, 1);
    }

    #[test]
    fn delegation_policy_intersection_enforces_stricter_bounds() {
        let parent_budget = DelegationBudget {
            max_context_tokens: Some(16_000),
            max_total_tokens: Some(40_000),
            max_cost_microunits: Some(2_000),
            deadline_unix_ms: Some(10_000),
            max_child_steps: Some(8),
        };
        let child_budget = DelegationBudget {
            max_context_tokens: Some(32_000),
            max_total_tokens: Some(10_000),
            max_cost_microunits: None,
            deadline_unix_ms: Some(12_000),
            max_child_steps: Some(4),
        };
        let parent_scope = DelegationScope {
            allowed_tools: vec!["workspace.read_file".into(), "coding.git_status".into()],
            allowed_permissions: vec!["read".into()],
            inherit_conversation: true,
            inherit_knowledge: false,
        };
        let requested_scope = DelegationScope {
            allowed_tools: vec!["coding.git_status".into(), "terminal.exec".into()],
            allowed_permissions: vec!["read".into(), "process".into()],
            inherit_conversation: true,
            inherit_knowledge: true,
        };

        let (budget, scope) = intersect_delegation_policy(
            &parent_budget,
            &child_budget,
            &parent_scope,
            &requested_scope,
        );
        assert_eq!(budget.max_context_tokens, Some(16_000));
        assert_eq!(budget.max_total_tokens, Some(10_000));
        assert_eq!(budget.max_cost_microunits, Some(2_000));
        assert_eq!(budget.deadline_unix_ms, Some(10_000));
        assert_eq!(budget.max_child_steps, Some(4));

        assert_eq!(scope.allowed_tools, vec!["coding.git_status"]);
        assert_eq!(scope.allowed_permissions, vec!["read"]);
        assert!(scope.inherit_conversation);
        assert!(!scope.inherit_knowledge);
    }
}
