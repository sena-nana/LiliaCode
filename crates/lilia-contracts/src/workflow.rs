use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    AgentSessionRef, AssignmentId, ConversationId, ProductRevision, ProjectId, TaskId, WorkflowId,
    WorkflowRunId,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "type"
)]
pub enum LiliaAgentWorkflow {
    #[serde(rename = "lilia_review")]
    LiliaReview {
        target: LiliaReviewTarget,
        #[serde(default)]
        instructions: Option<String>,
        #[serde(default)]
        delivery: Option<String>,
    },
    #[serde(rename = "lilia_fix_suggestion")]
    LiliaFixSuggestion {
        target: LiliaReviewTarget,
        #[serde(default)]
        instructions: Option<String>,
        #[serde(default)]
        mode: Option<String>,
    },
    #[serde(rename = "lilia_batch_apply")]
    LiliaBatchApply {
        source_turn_id: String,
        source_kind: String,
        source_summary: String,
        #[serde(default)]
        instructions: Option<String>,
    },
    #[serde(rename = "lilia_task_workflow")]
    LiliaTaskWorkflow {
        kind: String,
        #[serde(default)]
        instructions: Option<String>,
    },
    #[serde(rename = "lilia_goal")]
    LiliaGoal {
        action: String,
        #[serde(default)]
        objective: Option<String>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        token_budget: Option<u64>,
    },
    #[serde(rename = "lilia_compact")]
    LiliaCompact,
    #[serde(rename = "lilia_background_terminals_clean")]
    LiliaBackgroundTerminalsClean,
    #[serde(rename = "lilia_memory_mode")]
    LiliaMemoryMode { mode: String },
    #[serde(rename = "lilia_memory_reset")]
    LiliaMemoryReset,
    #[serde(rename = "lilia_config_diagnostics")]
    LiliaConfigDiagnostics {
        #[serde(default)]
        include_layers: Option<bool>,
    },
    #[serde(rename = "automation")]
    Automation { automation_run_id: String },
    #[serde(rename = "slash_command")]
    SlashCommand {
        command_id: String,
        source: String,
        #[serde(default)]
        arguments: BTreeMap<String, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum LiliaReviewTarget {
    #[serde(rename = "uncommittedChanges")]
    UncommittedChanges,
    #[serde(rename = "baseBranch")]
    BaseBranch { branch: String },
    #[serde(rename = "commit")]
    Commit { sha: String },
}

impl LiliaAgentWorkflow {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::LiliaReview { .. } => "lilia_review",
            Self::LiliaFixSuggestion { .. } => "lilia_fix_suggestion",
            Self::LiliaBatchApply { .. } => "lilia_batch_apply",
            Self::LiliaTaskWorkflow { .. } => "lilia_task_workflow",
            Self::LiliaGoal { .. } => "lilia_goal",
            Self::LiliaCompact => "lilia_compact",
            Self::LiliaBackgroundTerminalsClean => "lilia_background_terminals_clean",
            Self::LiliaMemoryMode { .. } => "lilia_memory_mode",
            Self::LiliaMemoryReset => "lilia_memory_reset",
            Self::LiliaConfigDiagnostics { .. } => "lilia_config_diagnostics",
            Self::Automation { .. } => "automation",
            Self::SlashCommand { .. } => "slash_command",
        }
    }

    pub fn automation_run_id(&self) -> Option<&str> {
        match self {
            Self::Automation { automation_run_id } => Some(automation_run_id),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductWorkflowStatus {
    Draft,
    Published,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductWorkflow {
    pub id: WorkflowId,
    pub name: String,
    pub version: u64,
    pub status: ProductWorkflowStatus,
    pub definition_ref: Option<String>,
    pub revision: ProductRevision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductWorkflowRunStatus {
    Queued,
    Running,
    #[serde(alias = "waiting_approval")]
    Waiting,
    Completed,
    Cancelled,
    Failed,
    /// The program ended while the step ran, and its conversation does not say how it ended.
    Interrupted,
}

impl ProductWorkflowRunStatus {
    pub const fn is_waiting_approval(self) -> bool {
        matches!(self, Self::Waiting)
    }
}

/// What one version of a workflow does. A run keeps the version it started with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub steps: Vec<WorkflowStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStep {
    pub id: String,
    #[serde(flatten)]
    pub action: WorkflowAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowAction {
    Agent(AgentStep),
}

/// Sends a prompt to a conversation and waits for the turn to end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStep {
    pub prompt: String,
    pub permission_mode: Option<String>,
    /// Most the step may spend, in US cents.
    pub cost_limit_cents: Option<u64>,
    /// Where the conversation is created if there is none yet.
    pub project_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductWorkflowRun {
    pub id: WorkflowRunId,
    pub workflow_id: WorkflowId,
    /// 0 if it was not recorded.
    pub workflow_version: u64,
    /// What the workflow was called when the run started.
    pub name: String,
    /// How the last step stands.
    pub status: ProductWorkflowRunStatus,
    pub project_id: Option<ProjectId>,
    /// In the order they were started.
    pub steps: Vec<WorkflowStepRun>,
}

/// One attempt at a step of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowStepRun {
    pub step_id: String,
    pub attempt: u32,
    pub status: ProductWorkflowRunStatus,
    pub conversation_id: Option<ConversationId>,
    pub agent_session: Option<AgentSessionRef>,
    /// The turn it wants from the agent, chosen before the turn starts. `None` in runs of versions
    /// that did not record it.
    pub turn_id: Option<String>,
    /// Unix epoch milliseconds, 0 if it was not recorded.
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub summary: String,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentStatus {
    Proposed,
    Accepted,
    Active,
    Completed,
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductAssignment {
    pub id: AssignmentId,
    pub task_id: TaskId,
    pub role: String,
    pub assignee: String,
    pub agent_profile_id: Option<String>,
    pub status: AssignmentStatus,
    pub revision: ProductRevision,
}

impl ProductWorkflow {
    pub fn new(id: WorkflowId, name: impl Into<String>) -> Result<Self, crate::ProductError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(crate::ProductError::InvalidInput {
                field: "name".into(),
                message: "workflow name must not be empty".into(),
            });
        }
        Ok(Self {
            id,
            name,
            version: 1,
            status: ProductWorkflowStatus::Draft,
            definition_ref: None,
            revision: ProductRevision::INITIAL,
        })
    }

    pub fn publish(&mut self) -> bool {
        if self.status == ProductWorkflowStatus::Published {
            return false;
        }
        self.status = ProductWorkflowStatus::Published;
        self.revision = self.revision.next();
        true
    }

    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        let next = if enabled {
            ProductWorkflowStatus::Published
        } else {
            ProductWorkflowStatus::Disabled
        };
        if self.status == next {
            return false;
        }
        self.status = next;
        self.revision = self.revision.next();
        true
    }
}

impl ProductAssignment {
    pub fn new(
        id: AssignmentId,
        task_id: TaskId,
        role: impl Into<String>,
        assignee: impl Into<String>,
    ) -> Result<Self, crate::ProductError> {
        let role = role.into();
        let assignee = assignee.into();
        if role.trim().is_empty() {
            return Err(crate::ProductError::InvalidInput {
                field: "role".into(),
                message: "assignment role must not be empty".into(),
            });
        }
        if assignee.trim().is_empty() {
            return Err(crate::ProductError::InvalidInput {
                field: "assignee".into(),
                message: "assignment assignee must not be empty".into(),
            });
        }
        Ok(Self {
            id,
            task_id,
            role,
            assignee,
            agent_profile_id: None,
            status: AssignmentStatus::Proposed,
            revision: ProductRevision::INITIAL,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AGENT_WORKFLOW_CONTRACT: &str = include_str!("../contracts/lilia-workflow-contract.json");

    #[test]
    fn stored_workflow_versions_keep_their_json() {
        let stored = json!({ "steps": [{
            "id": "agent",
            "kind": "agent",
            "prompt": "Summarize",
            "permissionMode": "auto_edit",
            "costLimitCents": 150,
            "projectId": "project-1"
        }] });

        let definition: WorkflowDefinition = serde_json::from_value(stored.clone()).unwrap();

        assert_eq!(serde_json::to_value(definition).unwrap(), stored);
    }

    #[test]
    fn agent_workflows_match_the_cross_end_manifest_and_round_trip() {
        let declared = serde_json::from_str::<serde_json::Value>(AGENT_WORKFLOW_CONTRACT).unwrap();
        let workflows = [
            LiliaAgentWorkflow::LiliaReview {
                target: LiliaReviewTarget::UncommittedChanges,
                instructions: None,
                delivery: None,
            },
            LiliaAgentWorkflow::LiliaFixSuggestion {
                target: LiliaReviewTarget::BaseBranch {
                    branch: "main".into(),
                },
                instructions: Some("inspect".into()),
                mode: Some("suggest".into()),
            },
            LiliaAgentWorkflow::LiliaBatchApply {
                source_turn_id: "turn-1".into(),
                source_kind: "review".into(),
                source_summary: "summary".into(),
                instructions: None,
            },
            LiliaAgentWorkflow::LiliaTaskWorkflow {
                kind: "frontend".into(),
                instructions: None,
            },
            LiliaAgentWorkflow::LiliaGoal {
                action: "set".into(),
                objective: Some("finish".into()),
                status: Some("active".into()),
                token_budget: Some(1_000),
            },
            LiliaAgentWorkflow::LiliaCompact,
            LiliaAgentWorkflow::LiliaBackgroundTerminalsClean,
            LiliaAgentWorkflow::LiliaMemoryMode {
                mode: "enabled".into(),
            },
            LiliaAgentWorkflow::LiliaMemoryReset,
            LiliaAgentWorkflow::LiliaConfigDiagnostics {
                include_layers: Some(true),
            },
            LiliaAgentWorkflow::Automation {
                automation_run_id: "run-1".into(),
            },
            LiliaAgentWorkflow::SlashCommand {
                command_id: "native:help".into(),
                source: "native".into(),
                arguments: BTreeMap::new(),
            },
        ];

        for workflow in workflows {
            let encoded = serde_json::to_value(&workflow).unwrap();
            assert_eq!(encoded["type"], json!(workflow.kind()));
            let entry = match workflow.kind() {
                "lilia_task_workflow" => &declared["taskWorkflow"],
                "lilia_review" => &declared["review"],
                "lilia_fix_suggestion" => &declared["fixSuggestion"],
                "lilia_batch_apply" => &declared["batchApply"],
                "lilia_goal" => &declared["goal"],
                "lilia_compact" => &declared["compact"],
                "lilia_background_terminals_clean" => &declared["backgroundTerminalsClean"],
                "lilia_memory_mode" => &declared["memoryMode"],
                "lilia_memory_reset" => &declared["memoryReset"],
                "lilia_config_diagnostics" => &declared["configDiagnostics"],
                "automation" => &declared["automation"],
                "slash_command" => &declared["slashCommand"],
                other => panic!("missing manifest route for {other}"),
            };
            assert_eq!(entry["type"], json!(workflow.kind()));
            assert_eq!(
                serde_json::from_value::<LiliaAgentWorkflow>(encoded).unwrap(),
                workflow
            );
        }
    }
}
