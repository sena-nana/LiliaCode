use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    AgentSessionRef, AssignmentId, ConversationId, ProductRevision, ProductTaskStatus, ProjectId,
    TaskId, WorkflowId, WorkflowRunId,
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

/// How a run or one attempt at a step stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductWorkflowRunStatus {
    /// The step is next and has not done anything yet.
    Queued,
    Running,
    #[serde(alias = "waiting_approval")]
    Waiting,
    Completed,
    Cancelled,
    Failed,
    /// The program ended while the step ran, and its conversation does not say how it ended.
    Interrupted,
    /// The user went on without a result of the step.
    Skipped,
}

impl ProductWorkflowRunStatus {
    pub const fn is_waiting_approval(self) -> bool {
        matches!(self, Self::Waiting)
    }
}

/// What one version of a workflow does. A run keeps the version it started with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub steps: Vec<WorkflowStep>,
}

impl WorkflowDefinition {
    pub fn step(&self, id: &str) -> Option<&WorkflowStep> {
        self.steps.iter().find(|step| step.id == id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStep {
    pub id: String,
    /// What the user calls it. Empty if it has no name of its own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(flatten)]
    pub action: WorkflowAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowAction {
    Agent(AgentStep),
    Condition(ConditionStep),
    Confirm(ConfirmStep),
    Wait(WaitStep),
}

/// Sends a prompt to the conversation of the step and waits for the turn to end.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStep {
    pub prompt: String,
    /// What the user allowed for this step, whatever the run may do. `None` is what the run may do.
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<ProductRole>,
    /// The name of the agent, for workflows without a task to take the agent of a role from. `None`
    /// is the default one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The agent has to say whether it found problems. A condition on its result asks for that too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks_for_problems: bool,
    /// `None` leaves each failure to the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<StepRetry>,
}

/// How a failed step is tried again without the user, if it did nothing and the failure may pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRetry {
    pub times: u32,
    pub after_secs: u32,
}

/// If it does not hold, the run goes on with the next step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionStep {
    pub when: StepCondition,
    pub then: ConditionOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum StepCondition {
    /// What the last attempt at an earlier agent step found. Never holds if it did not say.
    Result { step: String, problems: bool },
    /// The task of the run.
    TaskStatus { status: ProductTaskStatus },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ConditionOutcome {
    End,
    /// Goes back to an earlier agent step at most so many times in a run, then waits for the user.
    GoBack {
        step: String,
        times: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmStep {
    pub question: String,
    /// The earlier agent step that gets the comment if the user wants changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_back_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "until",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum WaitStep {
    Elapsed {
        minutes: u32,
    },
    /// The next time the clock shows `time`, such as `09:00`.
    TimeOfDay {
        time: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// Something happens to the task of the run, or happened already.
    Task {
        event: TaskEvent,
    },
}

/// What can start a workflow or end the waiting of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskEvent {
    /// The last task it had to wait for is done or gone.
    Ready,
    Done,
}

/// What an agent is responsible for in a task, whatever model or provider it uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductRole {
    Implement,
    Review,
    Test,
}

impl ProductRole {
    pub const ALL: [Self; 3] = [Self::Implement, Self::Review, Self::Test];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Implement => "implement",
            Self::Review => "review",
            Self::Test => "test",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Implement => "实现",
            Self::Review => "审查",
            Self::Test => "测试",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductWorkflowRun {
    pub id: WorkflowRunId,
    pub workflow_id: WorkflowId,
    /// 0 if it was not recorded.
    pub workflow_version: u64,
    /// What the workflow was called when the run started.
    pub name: String,
    pub status: ProductWorkflowRunStatus,
    pub project_id: Option<ProjectId>,
    pub task_id: Option<TaskId>,
    /// What steps without a mode of their own may do at most, fixed when the run starts.
    pub permission_mode: Option<String>,
    /// Most all steps and attempts may cost together, in US cents.
    pub cost_limit_cents: Option<u64>,
    /// The agents the task had for its roles when the run started. The others use the default one.
    pub agents: BTreeMap<ProductRole, String>,
    /// The agents that steps chose themselves, by step.
    pub step_agents: BTreeMap<String, String>,
    /// How many runs led to this one through the events they caused.
    pub chain_depth: u32,
    /// In the order they were started.
    pub steps: Vec<WorkflowStepRun>,
}

/// One attempt at a step of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowStepRun {
    pub step_id: String,
    pub attempt: u32,
    pub status: ProductWorkflowRunStatus,
    /// Set if and only if the status is [`ProductWorkflowRunStatus::Waiting`].
    pub waits_for: Option<StepWait>,
    /// When the waiting ends by itself, in Unix epoch milliseconds.
    pub due_at: Option<i64>,
    /// Where the step takes place. It is created when the step runs.
    pub conversation_id: Option<ConversationId>,
    pub agent_session: Option<AgentSessionRef>,
    /// The turn it wants from the agent, chosen before the turn starts. `None` in runs of versions
    /// that did not record it.
    pub turn_id: Option<String>,
    /// The most that the step may do without asking because the user lowered the mode of its
    /// conversation during the run. It holds for later attempts too.
    pub at_most_mode: Option<String>,
    /// Unix epoch milliseconds, 0 if it was not recorded.
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub summary: String,
    pub error: Option<String>,
    /// Whether the agent found problems, if it had to say so and did.
    pub problems: Option<bool>,
    /// What this attempt is to change about the one before.
    pub comment: Option<String>,
    /// The earlier step the run went back to from here, or the step itself if the user had it done
    /// again.
    pub goes_to: Option<String>,
    /// What the conversation had cost before, in millionths of a US dollar.
    pub cost_before: Option<u64>,
    /// What this attempt cost, in millionths of a US dollar.
    pub cost: Option<u64>,
}

impl ProductWorkflowRun {
    /// The name of the agent for the step `id`, `None` for the default one.
    pub fn agent_of(&self, id: &str, step: &AgentStep) -> Option<&str> {
        let of_role = || self.agents.get(&step.role?);
        let agent = self.step_agents.get(id).or_else(of_role);
        agent.map(String::as_str)
    }
}

impl WorkflowStepRun {
    /// Whether its turn works or waits for an answer in the conversation.
    pub fn is_at_work(&self) -> bool {
        self.status == ProductWorkflowRunStatus::Running || self.waits_for == Some(StepWait::Answer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepWait {
    /// The conversation waits for an approval or an answer.
    Answer,
    Confirmation,
    /// The agent did not say clearly whether it found problems.
    UnclearResult,
    /// The run used up what it may cost.
    CostLimit,
    /// The condition went back as often as it may.
    TooManyRounds,
    /// A time or an event of the task.
    Event,
    /// The time between two attempts.
    Retry,
}

impl StepWait {
    /// Whether only the user can end it.
    pub const fn is_for_user(self) -> bool {
        !matches!(self, Self::Event | Self::Retry)
    }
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
            "permissionMode": "auto_edit"
        }, {
            "id": "review",
            "name": "审查",
            "kind": "agent",
            "prompt": "Review",
            "permissionMode": "read_only",
            "role": "review",
            "asksForProblems": true,
            "retry": { "times": 2, "afterSecs": 60 }
        }, {
            "id": "again",
            "kind": "condition",
            "when": { "on": "result", "step": "review", "problems": true },
            "then": { "action": "go_back", "step": "agent", "times": 2 }
        }, {
            "id": "stop",
            "kind": "condition",
            "when": { "on": "task_status", "status": "cancelled" },
            "then": { "action": "end" }
        }, {
            "id": "wait",
            "kind": "wait",
            "until": "time_of_day",
            "time": "09:00"
        }, {
            "id": "confirm",
            "kind": "confirm",
            "question": "OK?",
            "sendBackTo": "agent"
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
