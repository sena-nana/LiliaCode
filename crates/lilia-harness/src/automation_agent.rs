//! What the agent step of an automation does with its conversation, and what its log says later.

use lilia_contracts::{
    AgentStep, ConversationId, ProductWorkflowRunStatus, ProjectId, WorkflowStepRun,
};
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentMessage, AgentRole, AgentRunStatus, AgentSession,
};

use crate::HarnessError;
use crate::automation_service::{AutomationAgent, AutomationExecutionOutcome, AutomationSpec};
use crate::conversation_bridge::LiliaConversationBridge;
use crate::permission_mode::LiliaPermissionMode;

impl AutomationAgent for LiliaConversationBridge<'_> {
    fn conversation(&self, automation: &AutomationSpec) -> Result<ConversationId, HarnessError> {
        let existing = automation
            .conversation_id
            .as_deref()
            .and_then(|id| ConversationId::new(id).ok());
        if let Some(existing) = existing
            && self.product_store.get_conversation(&existing).is_ok()
        {
            return Ok(existing);
        }
        let project_id = automation
            .project_id
            .as_deref()
            .and_then(|id| ProjectId::new(id).ok());
        let title = format!("Automation: {}", automation.name);
        Ok(self.create_conversation(project_id.as_ref(), &title)?.id)
    }

    fn run(
        &self,
        conversation_id: &ConversationId,
        step: &AgentStep,
        turn_id: &str,
    ) -> Result<AutomationExecutionOutcome, HarnessError> {
        if let Some(mode) = &step.permission_mode {
            let mode = LiliaPermissionMode::from_str_lossy(mode)
                .ok_or_else(|| HarnessError::Agent(format!("unknown permission mode `{mode}`")))?;
            self.set_conversation_lilia_permission_mode(conversation_id, mode)?;
        }
        let result = self.run_unattended_prompt(
            conversation_id,
            &step.prompt,
            turn_id.to_owned(),
            step.cost_limit_cents.map(|cents| cents as f64 / 100.0),
        )?;
        Ok(outcome(
            result.status,
            last_answer(&result.messages),
            self.bound_session(conversation_id),
        ))
    }
}

impl LiliaConversationBridge<'_> {
    /// How the turn that `step` wanted ended, or that it waits for the user, and when. `None` if it
    /// did not start or was cut off.
    pub(crate) fn logged_outcome(
        &self,
        step: &WorkflowStepRun,
    ) -> Option<(AutomationExecutionOutcome, u64)> {
        let wanted = step.turn_id.as_deref()?;
        let conversation_id = step.conversation_id.as_ref()?;
        let session = self.session_of(conversation_id)?;
        let (mut status, mut answer) = (None, String::new());
        for event in &session.events {
            match &event.event {
                AgentEvent::TurnState {
                    turn_id,
                    status: to,
                } if turn_id == wanted => {
                    status = Some((to.as_str(), logged_at(event)));
                }
                AgentEvent::FinalResponse {
                    turn_id, summary, ..
                } if turn_id == wanted => answer = summary.trim().to_owned(),
                _ => {}
            }
        }
        let (status, ended_at) = status?;
        let status = match status {
            "completed" => AgentRunStatus::Completed,
            "waiting_approval" => AgentRunStatus::WaitingApproval,
            "waiting_interaction" => AgentRunStatus::WaitingInteraction,
            // Turns that the program did not end are closed in the same way.
            "cancelled" if self.was_cut_off(conversation_id) => return None,
            "cancelled" => AgentRunStatus::Cancelled,
            "failed" => AgentRunStatus::Failed,
            "budget_exceeded" => AgentRunStatus::BudgetExceeded,
            _ => return None,
        };
        let outcome = outcome(status, answer, Some(session.session_id.clone()));
        Some((outcome, ended_at.max(step.started_at.max(0) as u64)))
    }

    /// The turns that started in the conversation since `at`, each with what it was asked. `None`
    /// if that cannot be read.
    pub(crate) fn turns_since(
        &self,
        conversation_id: &ConversationId,
        at: i64,
    ) -> Option<Vec<(String, String)>> {
        let Some(session_id) = self.bound_session(conversation_id) else {
            return Some(Vec::new());
        };
        let session = self.engine.get_session(&session_id).ok()?;
        let events = session.events.into_iter();
        let turns = events
            .filter(|event| logged_at(event) >= at.max(0) as u64)
            .filter_map(|event| match event.event {
                AgentEvent::UserMessage {
                    turn_id, content, ..
                } => Some((turn_id, content)),
                _ => None,
            });
        Some(turns.collect())
    }

    fn session_of(&self, conversation_id: &ConversationId) -> Option<AgentSession> {
        let session_id = self.bound_session(conversation_id)?;
        self.engine.get_session(&session_id).ok()
    }

    fn was_cut_off(&self, conversation_id: &ConversationId) -> bool {
        self.product_store
            .get_conversation(conversation_id)
            .map_or(true, |conversation| conversation.interrupted_at.is_some())
    }
}

fn logged_at(event: &AgentEventEnvelope) -> u64 {
    event.meta.timestamp_unix_ms
}

fn last_answer(messages: &[AgentMessage]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.role == AgentRole::Assistant && !message.content.trim().is_empty())
        .map(|message| message.content.trim().to_owned())
        .unwrap_or_default()
}

fn outcome(
    status: AgentRunStatus,
    summary: String,
    session_id: Option<String>,
) -> AutomationExecutionOutcome {
    let (status, error) = match status {
        AgentRunStatus::Completed => (ProductWorkflowRunStatus::Completed, None),
        AgentRunStatus::WaitingApproval | AgentRunStatus::WaitingInteraction => (
            ProductWorkflowRunStatus::Waiting,
            Some("需要人工审批，后台自动化已暂停"),
        ),
        AgentRunStatus::Cancelled => (
            ProductWorkflowRunStatus::Cancelled,
            Some("后台自动化已取消"),
        ),
        AgentRunStatus::BudgetExceeded => (
            ProductWorkflowRunStatus::Failed,
            Some("后台自动化超出步数或令牌预算"),
        ),
        AgentRunStatus::Failed => (ProductWorkflowRunStatus::Failed, Some("后台自动化执行失败")),
    };
    AutomationExecutionOutcome {
        status,
        session_id,
        summary,
        error: error.map(str::to_owned),
    }
}
