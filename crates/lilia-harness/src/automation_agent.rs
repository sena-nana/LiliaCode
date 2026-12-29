//! What an agent step of a workflow does with its conversation, and what its log says later.

use lilia_contracts::{
    Actor, AgentSessionRef, AgentStep, ConversationId, IdempotencyKey, ProductCommandMeta,
    ProductConversation, ProductError, ProductWorkflowRun, ProjectId, TaskId, WorkflowStepRun,
};
use lilia_product::workflow::{StepOutcome, StepResult};
use lilia_product::{ProductCommand, TaskChange};
use lilia_storage::LiliaDataPaths;
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentMessage, AgentRole, AgentRunStatus,
};

use crate::automation_service::{StepAgent, StepWork, Turns};
use crate::conversation_bridge::now_unix_ms;
use crate::conversation_stops::StopMark;
use crate::engine::LiliaAgentEngine;
use crate::model_middleware::{RunCostLimit, cost_refusal, is_cost_refusal};
use crate::permission_mode::{LiliaPermissionMode, ModeOfRun};
use crate::profile_store::{custom_profile_path, load_custom_profile};
use crate::runtime::LiliaTurnExecutor;
use crate::session_digest::TurnEnd;
use crate::session_recovery::recover_missed;
use crate::{ConversationRunState, HarnessError};

const DEFAULT_PROVIDER: &str = "lilia.provider.default";

/// Why an agent cannot do its work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentProblem {
    Deleted,
    Unreadable,
    ModelDeleted,
    NoModel,
}

impl AgentProblem {
    pub const fn user_message(self) -> &'static str {
        match self {
            Self::Deleted => "这个代理已被删除，请重新选择。",
            Self::Unreadable => "这个代理的设置无法读取，请重新选择。",
            Self::ModelDeleted => "这个代理的模型已被删除，请重新选择。",
            Self::NoModel => "还没有可用的模型，请先在设置中添加。",
        }
    }
}

const FAILED: &str = "没有完成";
/// The code of a turn that ended because its agent cannot go on.
pub(crate) const AGENT_IS_GONE: &str = "lilia.agent_is_gone";

impl StepAgent for LiliaTurnExecutor {
    fn stops_until_now(&self) -> StopMark {
        self.engine.conversation_stops().mark()
    }

    fn permission_ceiling(&self, conversation: Option<&ConversationId>) -> LiliaPermissionMode {
        match conversation {
            Some(id) if self.engine.plan_modes().is_enabled(id) => LiliaPermissionMode::ReadOnly,
            Some(id) => self
                .conversation_bridge()
                .conversation_lilia_permission_mode(id),
            None => self.global_lilia_permission_mode(),
        }
    }

    fn mode_of_agent(&self, agent: &str) -> Option<LiliaPermissionMode> {
        mode_of_agent(&self.engine, agent)
    }

    fn problem_with(&self, agent: Option<&str>) -> Option<AgentProblem> {
        profile_of(&self.engine, agent).err()
    }

    fn spent(&self, conversation: &ConversationId) -> Option<u64> {
        match self.product_store.get_conversation(conversation) {
            Err(ProductError::NotFound { .. }) => Some(0),
            _ => self.conversation_bridge().spent_micro_usd(conversation),
        }
    }

    fn run(&self, work: &StepWork<'_>) -> Result<StepResult, HarnessError> {
        let conversation = self.conversation_for(work)?;
        if !work.shares_conversation {
            let profile = profile_of(&self.engine, work.agent).map_err(refused)?;
            self.engine
                .conversation_overrides()
                .set_profile_override(conversation.id.as_str(), profile.as_deref())?;
        }
        for mode in [&work.step.permission_mode, &work.run.permission_mode] {
            mode.as_deref().map(permission_mode).transpose()?;
        }
        let mode = mode_of_step(&self.engine, work.run, work.step, work.agent);
        let (result, retry_in) = self
            .conversation_bridge()
            .since(work.since)
            .run_unattended_prompt(
                &conversation.id,
                work.prompt,
                work.turn_id.to_owned(),
                mode,
                work.cost_limit
                    .zip(work.run.cost_limit_cents)
                    .map(|(left, of_run)| RunCostLimit {
                        left_usd: left as f64 / 1e6,
                        of_run_usd: of_run as f64 / 100.0,
                    }),
            );
        let result = match result {
            Ok(result) => result_of(&result.status, last_answer(&result.messages)),
            Err(HarnessError::Cancelled { .. }) => {
                result_of(&AgentRunStatus::Cancelled, String::new())
            }
            Err(HarnessError::AnswerFirst) => return Err(HarnessError::AnswerFirst),
            Err(error) if is_cost_refusal(&error.to_string()) => StepResult {
                error: cost_refusal(&error.to_string()).map(str::to_owned),
                ..failed(String::new(), StepOutcome::CostLimit)
            },
            Err(error) => StepResult {
                retry_at_most: retry_in.map(|mode| mode.as_str().into()),
                ..failed(failure_of(&error), StepOutcome::Failed)
            },
        };
        Ok(StepResult {
            agent_session: self.session_of(&conversation.id).unwrap_or(None),
            ..result
        })
    }

    fn recover(&self, conversation: &ConversationId) -> Result<(), HarnessError> {
        // Without a session, or if it is damaged, the step fails by itself.
        let Ok(Some(session)) = self.session_of(conversation) else {
            return Ok(());
        };
        let store = self.product_store.as_ref();
        match recover_missed(&self.engine, store, conversation, session.as_str()) {
            Err(error) if error.is_log_lost() => Ok(()),
            recovered => recovered,
        }
    }

    fn waits_for_user(&self, conversation: &ConversationId) -> bool {
        self.engine.run_states().state(conversation) == ConversationRunState::WaitingUser
    }

    fn is_busy(&self, conversation: &ConversationId) -> bool {
        self.engine.run_states().is_busy(conversation)
    }

    fn turns_since(&self, conversation: &ConversationId, at: i64) -> Turns {
        let Some(session) = self.session_of(conversation)? else {
            return Ok(Some(Vec::new()));
        };
        let Some(session) = self.engine.find_session(session.as_str())? else {
            return Ok(None);
        };
        let events = session.events.into_iter();
        let turns = events
            .filter(|event| logged_at(event) >= at)
            .filter_map(|event| match event.event {
                AgentEvent::UserMessage {
                    turn_id, content, ..
                } => Some((turn_id, content)),
                _ => None,
            });
        Ok(Some(turns.collect()))
    }

    fn logged_result(&self, step: &WorkflowStepRun) -> Result<Option<StepResult>, HarnessError> {
        let Some(conversation_id) = &step.conversation_id else {
            return Ok(None);
        };
        let wanted = match &step.turn_id {
            Some(turn) => turn.clone(),
            // Older versions did not record it. The one that asked is the last one.
            None => {
                let turns = self.turns_since(conversation_id, step.started_at.max(1))?;
                let Some((turn, _)) = turns.into_iter().flatten().last() else {
                    return Ok(None);
                };
                turn
            }
        };
        let Some(session_id) = self.session_of(conversation_id)? else {
            return Ok(None);
        };
        let Some(session) = self.engine.find_session(session_id.as_str())? else {
            return Ok(None);
        };
        let (mut status, mut answer) = (None, String::new());
        for event in &session.events {
            match &event.event {
                AgentEvent::TurnState {
                    turn_id,
                    status: to,
                } if *turn_id == wanted => {
                    status = Some((to.as_str(), logged_at(event)));
                }
                AgentEvent::FinalResponse {
                    turn_id, summary, ..
                } if *turn_id == wanted => answer = summary.trim().to_owned(),
                _ => {}
            }
        }
        let Some((status, ended_at)) = status else {
            return Ok(None);
        };
        let was_cut_off = || {
            self.product_store
                .get_conversation(conversation_id)
                .map_or(true, |conversation| conversation.interrupted_at.is_some())
        };
        let status = match status {
            "completed" => AgentRunStatus::Completed,
            "waiting_approval" => AgentRunStatus::WaitingApproval,
            "waiting_interaction" => AgentRunStatus::WaitingInteraction,
            // Turns that the program did not end are closed in the same way.
            "cancelled" if was_cut_off() => return Ok(None),
            "cancelled" => AgentRunStatus::Cancelled,
            "failed" => AgentRunStatus::Failed,
            "budget_exceeded" => AgentRunStatus::BudgetExceeded,
            _ => return Ok(None),
        };
        let mut result = result_of(&status, answer);
        let digest = self.engine.persistence().digest(session_id.as_str());
        if status == AgentRunStatus::Failed
            && let Ok(Some(digest)) = digest
        {
            match &digest.end {
                TurnEnd::LimitReached => {
                    result.outcome = StepOutcome::CostLimit;
                    result.error = None;
                }
                TurnEnd::Failed(Some(failure)) if is_cost_refusal(&failure.code) => {
                    result.outcome = StepOutcome::CostLimit;
                    result.error = Some(failure.message.clone());
                }
                TurnEnd::Failed(Some(failure)) if failure.code == AGENT_IS_GONE => {
                    result.error = Some(failure.message.clone());
                }
                _ => {}
            }
        }
        Ok(Some(StepResult {
            agent_session: Some(session_id),
            finished_at: Some(ended_at.max(step.started_at)),
            ..result
        }))
    }

    fn end_turn(&self, step: &WorkflowStepRun) -> Result<(), HarnessError> {
        match &step.conversation_id {
            Some(conversation) => self
                .conversation_bridge()
                .end_turn(conversation, step.turn_id.as_deref()),
            None => Ok(()),
        }
    }
}

/// How `step` works if `agent` does it, which may have a mode of its own.
pub(crate) fn mode_of_step(
    engine: &LiliaAgentEngine,
    run: &ProductWorkflowRun,
    step: &AgentStep,
    agent: Option<&str>,
) -> ModeOfRun {
    let mut mode = ModeOfRun::of(step, run);
    if mode.wanted.is_none() {
        let own = agent.and_then(|name| mode_of_agent(engine, name));
        mode.at_most = match (mode.at_most, own) {
            (Some(at_most), Some(own)) => Some(at_most.at_most(own)),
            (at_most, own) => at_most.or(own),
        };
    }
    mode
}

fn mode_of_agent(engine: &LiliaAgentEngine, agent: &str) -> Option<LiliaPermissionMode> {
    let profile = profile_of(engine, Some(agent)).ok()??;
    engine.effective_lilia_permission_for_profile(&profile)
}

/// The profile of an agent by its name, `None` for the default one.
pub(crate) fn profile_of(
    engine: &LiliaAgentEngine,
    agent: Option<&str>,
) -> Result<Option<String>, AgentProblem> {
    let Some(name) = agent else {
        let has_model = engine.has_registered_provider();
        return has_model.then_some(None).ok_or(AgentProblem::NoModel);
    };
    let paths = LiliaDataPaths::from_home(engine.lilia_home());
    if !custom_profile_path(&paths, name).is_ok_and(|path| path.exists()) {
        return Err(AgentProblem::Deleted);
    }
    let spec = load_custom_profile(&paths, name).map_err(|_| AgentProblem::Unreadable)?;
    let provider = spec.provider_instance_id.trim();
    // A turn would quietly take another model instead.
    if provider.is_empty() || provider == DEFAULT_PROVIDER {
        profile_of(engine, None)?;
    } else if !engine.is_provider_registered(provider) {
        return Err(AgentProblem::ModelDeleted);
    }
    if !engine.is_profile_configured(&spec.profile_id) {
        return Err(AgentProblem::Unreadable);
    }
    Ok(Some(spec.profile_id))
}

impl LiliaTurnExecutor {
    fn conversation_for(&self, work: &StepWork<'_>) -> Result<ProductConversation, HarnessError> {
        match self.product_store.get_conversation(work.conversation) {
            Err(ProductError::NotFound { .. }) => {}
            stored => return Ok(stored?),
        }
        let project = match &work.run.project_id {
            Some(project) => match self.product_store.get_project(project) {
                Err(ProductError::NotFound { .. }) => {
                    return Err(HarnessError::Agent("项目已删除。".into()));
                }
                found => found?.id,
            },
            None => self.default_project()?,
        };
        let mut conversation =
            ProductConversation::new(work.conversation.clone(), project, work.title)?;
        conversation.created_at = now_unix_ms();
        conversation.updated_at = conversation.created_at;
        conversation.workflow_run_id = (!work.shares_conversation).then(|| work.run.id.clone());
        let conversation = self.product_store.create_conversation(conversation)?;
        if let Some(task) = &work.run.task_id {
            self.link(work.run, &conversation.id, task)?;
        }
        Ok(conversation)
    }

    fn default_project(&self) -> Result<ProjectId, HarnessError> {
        Ok(self
            .product_store
            .ensure_default_workspace_project(None)?
            .id)
    }

    fn link(
        &self,
        run: &ProductWorkflowRun,
        conversation: &ConversationId,
        task: &TaskId,
    ) -> Result<(), HarnessError> {
        let id = format!("{}:{conversation}", run.id);
        let mut meta = ProductCommandMeta::create(id.clone(), IdempotencyKey::new(id)?)?;
        meta.actor = Some(Actor::Workflow {
            run: run.id.clone(),
        });
        let command = ProductCommand::ChangeTask {
            id: task.clone(),
            change: TaskChange::LinkConversation(conversation.clone()),
        };
        self.product_service
            .execute(&meta, &command)
            .map_err(|error| HarnessError::Agent(error.to_string()))?;
        Ok(())
    }

    fn session_of(
        &self,
        conversation: &ConversationId,
    ) -> Result<Option<AgentSessionRef>, HarnessError> {
        let session = self.conversation_bridge().bound_session(conversation)?;
        Ok(session.map(AgentSessionRef::new).transpose()?)
    }
}

fn permission_mode(mode: &str) -> Result<LiliaPermissionMode, HarnessError> {
    LiliaPermissionMode::from_str_lossy(mode)
        .ok_or_else(|| HarnessError::Agent(format!("unknown permission mode `{mode}`")))
}

/// Why a step failed, in words for the user. Its conversation has the details.
pub(crate) fn failure_of(error: &HarnessError) -> String {
    let message = error.user_message();
    match failure_words(&message) {
        Some(words) => words.to_owned(),
        None if message.is_ascii() => FAILED.to_owned(),
        None => message,
    }
}

/// What the user reads about an error whose text has the code of a known kind.
pub(crate) fn failure_words(error: &str) -> Option<&'static str> {
    let words = [
        ("agent.credential.", "凭据配置错误。"),
        ("agent.adapter.authentication", "凭据配置错误。"),
        ("agent.adapter.timeout", "模型请求超时。"),
        (
            "agent.adapter.rate_limited",
            "模型请求过于频繁，请稍后再试。",
        ),
        ("agent.adapter.", "模型请求失败。"),
        ("agent.model.", "模型请求失败。"),
    ];
    let known = words.into_iter().find(|(code, _)| error.contains(code));
    known.map(|(_, words)| words)
}

fn refused(problem: AgentProblem) -> HarnessError {
    HarnessError::Agent(problem.user_message().into())
}

fn logged_at(event: &AgentEventEnvelope) -> i64 {
    event.meta.timestamp_unix_ms as i64
}

pub(crate) fn failed(error: String, outcome: StepOutcome) -> StepResult {
    StepResult {
        outcome,
        agent_session: None,
        finished_at: None,
        summary: String::new(),
        error: Some(error),
        cost: None,
        retry_at_most: None,
    }
}

fn last_answer(messages: &[AgentMessage]) -> String {
    // A step without an answer must not show the one before.
    let asked = messages
        .iter()
        .rposition(|message| message.role == AgentRole::User);
    messages[asked.map_or(0, |at| at + 1)..]
        .iter()
        .rev()
        .find(|message| message.role == AgentRole::Assistant && !message.content.trim().is_empty())
        .map(|message| message.content.trim().to_owned())
        .unwrap_or_default()
}

fn result_of(status: &AgentRunStatus, summary: String) -> StepResult {
    let (outcome, error) = match status {
        AgentRunStatus::Completed => (StepOutcome::Completed, None),
        AgentRunStatus::WaitingApproval | AgentRunStatus::WaitingInteraction => {
            (StepOutcome::WaitsForAnswer, Some("等你处理"))
        }
        AgentRunStatus::Cancelled => (StepOutcome::Cancelled, Some("已终止")),
        AgentRunStatus::BudgetExceeded => (StepOutcome::Failed, Some("已达到预算上限")),
        AgentRunStatus::Failed => (StepOutcome::Failed, Some(FAILED)),
    };
    StepResult {
        outcome,
        agent_session: None,
        finished_at: None,
        summary,
        error: error.map(str::to_owned),
        cost: None,
        retry_at_most: None,
    }
}
