use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    Actor, AgentSessionBinding, AgentSessionRef, AgentStep, BindingId, ConversationId,
    ConversationWorkspace, ExpectedRevision, ProductConversation, ProductRevision,
    ProductWorkflowRun, Project, ProjectArchiveState, ProjectId, SubagentContinueRefusal,
    WorkflowAction,
};
use lilia_plugin_extensions::HookDecisionKind;
use lilia_plugin_project::{WRITE_TOOLS, check_call};
use lilia_plugin_workspace::WorkspaceSandbox;
use lilia_storage::ProductRepository;
use mutsuki_agent_contracts::{
    AGENT_MESSAGE_CONTEXT_INJECTIONS_META, AGENT_MESSAGE_CONTEXT_PLACEMENT_META, AgentContentPart,
    AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentMessage, AgentMessageContextInjection,
    AgentPermissionMode, AgentRole, AgentRunRequest, AgentRunResult, AgentRunStatus, AgentSession,
    AgentToolListRequest, AgentUsage, ApprovalDenialPolicy, CONTEXT_SOURCE_PROMPT,
    ContextInjectionPlacement, ContextProvenance, InteractionRequest, InteractionResolution,
    PermissionDecision, PermissionDecisionKind, PermissionRequest, SubAgentRunStatus,
    ToolSideEffect,
};

const DEFAULT_CODING_MAX_STEPS: u32 = 24;
const MAX_TRANSIENT_TURN_RETRIES: usize = 2;
const PERMISSION_REQUEST_LABEL: &str = "PermissionRequest";
/// Marks the event that stores that only the criteria of a call were approved.
const CRITERIA_ONLY_SOURCE: &str = "lilia.approval.criteria_only";
const APPROVAL_KIND: &str = "approval";
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::HarnessError;
use crate::automation_agent::{AGENT_IS_GONE, mode_of_step, profile_of};
use crate::checkpoint::{
    CheckpointRestorePreview, CheckpointRestoreResult, RestoreChoice, WorkspaceCheckpointSummary,
};
use crate::compact::{
    ContextBudgetPlan, ContextCompactionOptions, ContextCompactionReport, build_compacted_events,
    build_compaction_summary_message, build_deterministic_summary,
    build_model_compaction_prompt_bounded, estimate_messages_tokens,
    estimate_prompt_overhead_tokens, partition_session_for_compaction_with_budget,
    summarized_messages,
};
use crate::conversation_stops::StopMark;
use crate::conversation_turns::ConversationTurn;
use crate::conversation_workspace::forked_workspace;
use crate::editor_context::{EDITOR_CONTEXT_META, EditorContext};
use crate::engine::{
    ConversationStreamHandle, LiliaAgentEngine, ReasoningEffort, append_hook_notices_to_reason,
    has_message_of,
};
use crate::mode::{LiliaMode, builtin_profile_id};
use crate::model_middleware::{RunCostLimit, RunLimitGuard, is_cost_refusal};
use crate::permission_mode::{
    AutomaticDecision, LiliaPermissionMode, ModeOfRun, RunPermissionGuard,
};
use crate::plan_mode::{
    plan_mode_active_reminder, plan_mode_approved_reminder, plan_mode_exited_reminder,
    resolution_approves_plan,
};
use crate::project_overview::spent_usd;
use crate::prompt_engine::ResolvedPromptTarget;
use crate::run_state::{ActiveRun, ConversationRunState};
use crate::sent_message::{self, SentMessage};
use crate::session_recovery::{recover_missed, recover_missed_for_reading};
use crate::subagent::{
    StartedBy, SubagentExecutionResult, SubagentNode, SubagentSpawnRequest, SubagentWorktreeDiff,
    SubagentWorktreeMergeResult, child_session_id,
};
use crate::subagent_run::SubagentOverview;
use crate::timeline_projection::approval_lines;
use crate::trajectory::LiliaTrajectoryView;
use crate::waiting_approval::{
    ApprovalAnswer, CriteriaOnly, JudgedCall, PendingApproval, TaskApproval, decision_for,
    is_answer, waiting_calls,
};

const MICRO_USD_PER_CENT: u64 = 10_000;

/// Result of phase 1 of a two-phase regenerate or edit-and-resend turn.
///
/// The conversation binding in `product.db` already points to `session_id`, so callers can call
/// `subscribe_session_stream(&prepared.session_id)` BEFORE executing `run_prepared_turn(prepared)`
/// without losing any live `ReasoningDelta`, `MessageDelta`, or tool events.
///
/// Other runs of the conversation wait until it was run or is dropped. One that was read from JSON
/// waits like any other run.
#[derive(Debug, Serialize, Deserialize)]
pub struct PreparedConversationTurn {
    #[serde(rename = "task_id")]
    pub conversation_id: ConversationId,
    pub session_id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<AgentContentPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorContext>,
    pub user_turn_index: usize,
    /// The message, if it is the one that was sent before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent: Option<SentMessage>,
    #[serde(skip)]
    place: Option<RunPlace>,
}

impl PreparedConversationTurn {
    /// Names the message, so that its sender finds it in the conversation.
    pub fn name_message(&mut self, id: String) {
        self.sent = Some(match self.sent.take() {
            Some(sent) => sent.renamed(id),
            None => SentMessage::new(id),
        });
    }
}

/// The time in which one run of a conversation works.
#[derive(Debug)]
struct RunPlace {
    turn: ConversationTurn,
    /// After the turn, so that the next one is known before the conversation could settle.
    _waited: Option<ActiveRun>,
}

/// Conversation-first bridge over [`ProductRepository`] (`product.db`) and [`LiliaAgentEngine`] (`sessions.sqlite3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversationReadOnlyReason {
    HistoryUnreadable,
    ConversationArchived,
    ProjectArchived,
}

impl ConversationReadOnlyReason {
    pub const fn user_message(self) -> &'static str {
        match self {
            Self::HistoryUnreadable => "这个会话的历史无法读取，数据没有被修改。",
            Self::ConversationArchived => "该对话已归档，无法继续对话，请先取消归档",
            Self::ProjectArchived => "该对话所属工作区已归档，无法继续对话，请先取消归档工作区",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversationAccessState {
    Writable,
    ReadOnly(ConversationReadOnlyReason),
}

/// Why no subagent of the conversation can go on.
fn refusal_of_access(access: ConversationAccessState) -> Option<SubagentContinueRefusal> {
    match access {
        ConversationAccessState::Writable => None,
        ConversationAccessState::ReadOnly(ConversationReadOnlyReason::HistoryUnreadable) => {
            Some(SubagentContinueRefusal::NoRecord)
        }
        ConversationAccessState::ReadOnly(ConversationReadOnlyReason::ConversationArchived) => {
            Some(SubagentContinueRefusal::ConversationArchived)
        }
        ConversationAccessState::ReadOnly(ConversationReadOnlyReason::ProjectArchived) => {
            Some(SubagentContinueRefusal::ProjectArchived)
        }
    }
}

/// Without knowing where the agent of a conversation works, nothing may run for it.
fn require_readable_workspace(conversation: &ProductConversation) -> Result<(), HarnessError> {
    if conversation.workspace == ConversationWorkspace::Unreadable {
        return Err(HarnessError::WorkspaceUnreadable);
    }
    Ok(())
}

/// The turns that did not end, those that wait for the user included.
fn open_and_waiting_turns(session: &AgentSession) -> Vec<String> {
    let mut turns = crate::session_store::detect_interrupted_turns(session);
    let approvals = waiting_calls(session).into_iter();
    let questions = crate::ask_user::pending_interactions_from_events(&session.events);
    let waiting = approvals
        .map(|(request, _)| request.turn_id)
        .chain(questions.into_iter().map(|request| request.turn_id));
    for turn_id in waiting {
        if !turns.contains(&turn_id) {
            turns.push(turn_id);
        }
    }
    turns
}

pub(crate) fn create_project_in(
    store: &dyn ProductRepository,
    name: &str,
    workspace_path: Option<&str>,
) -> Result<Project, HarnessError> {
    let project_id = ProjectId::new(format!("proj-{}", Uuid::new_v4()))?;
    let mut project = Project::new(project_id, name)?;
    project.workspace_path = workspace_path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Ok(store.create_project(project)?)
}

pub(crate) fn create_conversation_in(
    store: &dyn ProductRepository,
    project_id: Option<&ProjectId>,
    title: &str,
    fork: Option<(ConversationId, ConversationWorkspace)>,
) -> Result<ProductConversation, HarnessError> {
    let resolved_project_id = match project_id {
        Some(pid) => {
            let _ = store.get_project(pid)?;
            pid.clone()
        }
        None => store.ensure_default_workspace_project(None)?.id,
    };
    let conversation_id = ConversationId::new(format!("conv-{}", Uuid::new_v4()))?;
    let mut conversation = ProductConversation::new(conversation_id, resolved_project_id, title)?;
    let now = now_unix_ms();
    conversation.created_at = now;
    conversation.updated_at = now;
    if let Some((source, workspace)) = fork {
        conversation.forked_from = Some(source);
        conversation.workspace = workspace;
    }
    Ok(store.create_conversation(conversation)?)
}

pub struct LiliaConversationBridge<'a> {
    pub(crate) product_store: &'a dyn ProductRepository,
    pub(crate) engine: &'a LiliaAgentEngine,
    default_profile_id: Cow<'a, str>,
    default_permission_mode: LiliaPermissionMode,
    /// Later stops end what is run through this.
    since: StopMark,
}

impl<'a> LiliaConversationBridge<'a> {
    pub fn new(
        product_store: &'a dyn ProductRepository,
        engine: &'a LiliaAgentEngine,
        default_profile_id: impl Into<Cow<'a, str>>,
        default_permission_mode: impl Into<LiliaPermissionMode>,
    ) -> Self {
        Self {
            product_store,
            engine,
            default_profile_id: default_profile_id.into(),
            default_permission_mode: default_permission_mode.into(),
            since: engine.conversation_stops().mark(),
        }
    }

    pub(crate) fn since(mut self, mark: StopMark) -> Self {
        self.since = mark;
        self
    }

    /// The same, but only stops from now on count.
    pub(crate) fn renewed(&self) -> Self {
        Self {
            product_store: self.product_store,
            engine: self.engine,
            default_profile_id: self.default_profile_id.clone(),
            default_permission_mode: self.default_permission_mode,
            since: self.engine.conversation_stops().mark(),
        }
    }

    fn is_stopped(&self, conversation_id: &ConversationId) -> bool {
        let stops = self.engine.conversation_stops();
        stops.is_stopped_since(conversation_id, self.since)
    }

    /// Whether the turn at work in the conversation is not to go on. Only its own run asks.
    fn is_turn_over(&self, conversation_id: &ConversationId) -> bool {
        self.is_stopped(conversation_id)
            || self.engine.conversation_turns().is_ended(conversation_id)
    }

    fn unless_stopped(&self, conversation_id: &ConversationId) -> Result<(), HarnessError> {
        match self.is_stopped(conversation_id) {
            true => Err(stopped()),
            false => Ok(()),
        }
    }

    fn unless_turn_over(&self, conversation_id: &ConversationId) -> Result<(), HarnessError> {
        match self.is_turn_over(conversation_id) {
            true => Err(stopped()),
            false => Ok(()),
        }
    }

    /// Waits until the runs of the conversation that came before are over.
    fn enter(&self, conversation_id: &ConversationId, turn_id: &str) -> RunPlace {
        let turns = self.engine.conversation_turns();
        if let Some(turn) = turns.try_enter(conversation_id, turn_id) {
            return RunPlace {
                turn,
                _waited: None,
            };
        }
        let waited = self.engine.run_states().expect_run(conversation_id);
        RunPlace {
            turn: turns.enter(conversation_id, turn_id),
            _waited: Some(waited),
        }
    }

    /// Ends a turn that would wait for the user, who stopped it before it was known to wait.
    fn end_waiting_if_stopped(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
        turn_id: &str,
        result: AgentRunResult,
    ) -> Result<AgentRunResult, HarnessError> {
        let is_waiting = matches!(
            result.status,
            AgentRunStatus::WaitingApproval | AgentRunStatus::WaitingInteraction
        );
        if is_waiting && let Err(stopped) = self.unless_turn_over(conversation_id) {
            let turns = [turn_id.to_owned()];
            let reason = "Tool execution was cancelled before completion.";
            let _ = self.engine.close_turns(session_id, &turns, reason);
            return Err(stopped);
        }
        Ok(result)
    }

    fn effective_profile_id_for_conversation(&self, conversation_id: &ConversationId) -> String {
        match self.conversation_mode_override(conversation_id) {
            Some(mode) => builtin_profile_id(mode),
            None => self
                .engine
                .conversation_overrides()
                .profile_override(conversation_id.as_str())
                // One that was deleted leaves its conversations usable.
                .filter(|profile| self.engine.is_profile_configured(profile))
                .unwrap_or_else(|| self.default_profile_id.as_ref().to_owned()),
        }
    }

    pub fn conversation_mode_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<LiliaMode> {
        self.engine
            .conversation_overrides()
            .mode_override(conversation_id.as_str())
    }

    /// Pins `conversation_id` to a builtin mode, or returns it to the workspace-wide profile with `None`.
    pub fn set_conversation_mode_override(
        &self,
        conversation_id: &ConversationId,
        mode: Option<LiliaMode>,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .conversation_overrides()
            .set_mode_override(conversation_id.as_str(), mode)
    }

    pub fn conversation_cost_limit_usd(&self, conversation_id: &ConversationId) -> Option<f64> {
        self.engine
            .conversation_cost_limit_usd(conversation_id.as_str())
    }

    pub fn set_conversation_cost_limit_usd(
        &self,
        conversation_id: &ConversationId,
        limit: Option<f64>,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .set_conversation_cost_limit_usd(conversation_id.as_str(), limit)
    }

    /// Carries spend recorded by earlier processes into the live cost ledger.
    fn seed_conversation_cost(&self, conversation_id: &ConversationId) {
        self.engine
            .seed_conversation_cost(conversation_id.as_str(), || {
                // What was spent has no price yet, and nothing can run either.
                let has_provider = self.engine.has_registered_provider();
                has_provider.then(|| spent_usd(self.engine, conversation_id).ok())?
            });
    }

    fn effective_permission_mode_for_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> AgentPermissionMode {
        self.effective_lilia_permission_mode_for_conversation(conversation_id)
            .as_agent_mode()
    }

    /// Permission mode passed into Mutsuki's `AgentLoop`: routes `AutoEdit`/`Bypass`
    /// through `Ask` + `settle_waiting_approvals` so durable rules and
    /// safe-bypass policies apply uniformly without hitting Mutsuki's `Full` event-queue gap.
    fn effective_mutsuki_permission_mode_for_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> AgentPermissionMode {
        match self.effective_permission_mode_for_conversation(conversation_id) {
            AgentPermissionMode::ReadOnly => AgentPermissionMode::ReadOnly,
            AgentPermissionMode::Ask | AgentPermissionMode::Full => AgentPermissionMode::Ask,
        }
    }

    /// The mode the turn at work in the conversation, or else its next one, works in.
    pub fn effective_lilia_permission_mode_for_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> LiliaPermissionMode {
        if self.is_conversation_plan_mode(conversation_id) {
            LiliaPermissionMode::ReadOnly
        } else {
            self.engine.effective_lilia_permission_mode(
                Some(conversation_id),
                Some(&self.effective_profile_id_for_conversation(conversation_id)),
                self.default_permission_mode,
            )
        }
    }

    pub fn conversation_permission_mode(
        &self,
        conversation_id: &ConversationId,
    ) -> AgentPermissionMode {
        self.conversation_lilia_permission_mode(conversation_id)
            .as_agent_mode()
    }

    /// The mode the user chose for the conversation, also while a workflow run works there in
    /// another one.
    pub fn conversation_lilia_permission_mode(
        &self,
        conversation_id: &ConversationId,
    ) -> LiliaPermissionMode {
        let chosen = self.engine.permission_modes().chosen_mode(conversation_id);
        chosen.unwrap_or_else(|| {
            self.engine.unchosen_lilia_permission_mode(
                Some(&self.effective_profile_id_for_conversation(conversation_id)),
                self.default_permission_mode,
            )
        })
    }

    /// For conversations from now on. Those there are keep the mode they show, except the ones of
    /// workflow runs, which follow until the user goes on in them.
    pub fn set_global_lilia_permission_mode(
        &self,
        mode: LiliaPermissionMode,
    ) -> Result<(), HarnessError> {
        let kept = self.conversations_of_the_user()?.into_iter().map(|id| {
            let mode = self.conversation_lilia_permission_mode(&id);
            (id, mode)
        });
        let kept: Vec<_> = kept.collect();
        self.engine
            .permission_modes()
            .set_global_default(mode, kept)
    }

    /// For conversations from now on, like [`Self::set_global_lilia_permission_mode`].
    pub fn set_default_reasoning_effort(
        &self,
        effort: ReasoningEffort,
    ) -> Result<(), HarnessError> {
        self.engine
            .conversation_overrides()
            .set_default_reasoning_effort(effort, self.conversations_of_the_user()?)
    }

    fn conversations_of_the_user(&self) -> Result<Vec<ConversationId>, HarnessError> {
        let conversations = self.product_store.list_conversations()?.into_iter();
        Ok(conversations
            .filter(|conversation| conversation.workflow_run_id.is_none())
            .map(|conversation| conversation.id)
            .collect())
    }

    /// What `conversation_id` may do no longer changes with what is chosen elsewhere. As long as
    /// nothing was chosen anywhere, its agent decides that.
    pub(crate) fn pin_permission_mode(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<(), HarnessError> {
        self.engine
            .permission_modes()
            .pin_mode(conversation_id, None)
    }

    pub fn set_conversation_permission_mode(
        &self,
        conversation_id: &ConversationId,
        mode: AgentPermissionMode,
    ) -> Result<(), HarnessError> {
        let mode = LiliaPermissionMode::from_agent_mode(mode);
        self.set_conversation_lilia_permission_mode(conversation_id, mode)
    }

    pub fn set_conversation_lilia_permission_mode(
        &self,
        conversation_id: &ConversationId,
        mode: LiliaPermissionMode,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        // Before the mode of a run that begins meanwhile is known to the registry.
        if let Some(store) = self.engine.product_store() {
            store.limit_workflow_mode(conversation_id, |limit| {
                let limit = limit.and_then(LiliaPermissionMode::from_str_lossy);
                limit.map_or(mode, |limit| limit.at_most(mode)).as_str()
            })?;
        }
        self.engine
            .permission_modes()
            .set_lilia_mode(conversation_id, mode)
    }

    pub fn conversation_provider_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<String> {
        self.engine
            .conversation_overrides()
            .provider_override(conversation_id.as_str())
    }

    pub fn set_conversation_provider_override(
        &self,
        conversation_id: &ConversationId,
        provider_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .conversation_overrides()
            .set_provider_override(conversation_id.as_str(), provider_id)
    }

    pub fn conversation_model_override(&self, conversation_id: &ConversationId) -> Option<String> {
        self.engine
            .conversation_overrides()
            .model_override(conversation_id.as_str())
    }

    pub fn set_conversation_model_override(
        &self,
        conversation_id: &ConversationId,
        model: Option<&str>,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .conversation_overrides()
            .set_model_override(conversation_id.as_str(), model)
    }

    pub fn conversation_reasoning_effort(
        &self,
        conversation_id: &ConversationId,
    ) -> ReasoningEffort {
        self.engine
            .conversation_overrides()
            .reasoning_effort(conversation_id.as_str())
    }

    pub fn set_conversation_reasoning_effort(
        &self,
        conversation_id: &ConversationId,
        effort: ReasoningEffort,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .conversation_overrides()
            .set_reasoning_effort(conversation_id.as_str(), effort)
    }

    pub fn conversation_temperature_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<f32> {
        self.engine
            .conversation_overrides()
            .temperature_override(conversation_id.as_str())
    }

    pub fn set_conversation_temperature_override(
        &self,
        conversation_id: &ConversationId,
        temperature: Option<f32>,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .conversation_overrides()
            .set_temperature_override(conversation_id.as_str(), temperature)
    }

    pub fn conversation_max_output_tokens_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<u32> {
        self.engine
            .conversation_overrides()
            .max_output_tokens_override(conversation_id.as_str())
    }

    pub fn set_conversation_max_output_tokens_override(
        &self,
        conversation_id: &ConversationId,
        max_tokens: Option<u32>,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .conversation_overrides()
            .set_max_output_tokens_override(conversation_id.as_str(), max_tokens)
    }

    pub fn conversation_thinking_budget_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<u64> {
        self.engine
            .conversation_overrides()
            .thinking_budget_override(conversation_id.as_str())
    }

    pub fn set_conversation_thinking_budget_override(
        &self,
        conversation_id: &ConversationId,
        budget: Option<u64>,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .conversation_overrides()
            .set_thinking_budget_override(conversation_id.as_str(), budget)
    }

    fn apply_conversation_request_overrides(
        &self,
        conversation_id: &ConversationId,
        profile_id: &str,
        reasoning_effort: ReasoningEffort,
        request: &mut AgentRunRequest,
    ) {
        let (resolved_provider, resolved_model) = self.engine.resolve_effective_provider_and_model(
            profile_id,
            Some(conversation_id),
            None,
            None,
        );
        request.provider_hint = resolved_provider;
        request.model = resolved_model;
        let mut meta = match request.metadata.take() {
            Some(serde_json::Value::Object(obj)) => obj,
            _ => serde_json::Map::new(),
        };
        if let Some(effort_val) = reasoning_effort.metadata_value() {
            meta.insert("reasoningEffort".into(), serde_json::json!(effort_val));
        }
        if let Some(temp) = self.conversation_temperature_override(conversation_id) {
            meta.insert("temperature".into(), serde_json::json!(temp));
        }
        if let Some(max_tok) = self
            .engine
            .model_max_output_tokens(request.provider_hint.as_deref(), request.model.as_deref())
        {
            meta.insert("max_output_tokens".into(), serde_json::json!(max_tok));
        }
        if let Some(max_tok) = self.conversation_max_output_tokens_override(conversation_id) {
            meta.insert("max_output_tokens".into(), serde_json::json!(max_tok));
        }
        if let Some(budget) = self.conversation_thinking_budget_override(conversation_id) {
            meta.insert("thinking_budget_tokens".into(), serde_json::json!(budget));
        }
        if !meta.is_empty() {
            request.metadata = Some(serde_json::Value::Object(meta));
        }
    }

    pub fn allow_tool_for_session(
        &self,
        conversation_id: &ConversationId,
        tool_name: &str,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .permission_modes()
            .allow_tool_for_session(conversation_id, tool_name)
    }

    pub fn session_allowed_tools(&self, conversation_id: &ConversationId) -> Vec<String> {
        self.engine
            .permission_modes()
            .session_allowed_tools(conversation_id)
    }

    pub fn clear_session_allowed_tools(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<(), HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        self.engine
            .permission_modes()
            .clear_session_allowed_tools(conversation_id)
    }

    pub fn create_project(
        &self,
        name: &str,
        workspace_path: Option<&str>,
    ) -> Result<Project, HarnessError> {
        create_project_in(self.product_store, name, workspace_path)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, HarnessError> {
        Ok(self.product_store.list_projects()?)
    }

    pub fn create_conversation(
        &self,
        project_id: Option<&ProjectId>,
        title: &str,
    ) -> Result<ProductConversation, HarnessError> {
        let made = create_conversation_in(self.product_store, project_id, title, None)?;
        if let Err(error) = self.pin_permission_mode(&made.id) {
            let _ = self.delete_conversation(&made.id);
            return Err(error);
        }
        Ok(made)
    }

    pub fn list_conversations(&self) -> Result<Vec<ProductConversation>, HarnessError> {
        Ok(self.product_store.list_conversations()?)
    }

    pub fn is_conversation_plan_mode(&self, conversation_id: &ConversationId) -> bool {
        self.engine.plan_modes().is_enabled(conversation_id)
    }

    pub fn set_conversation_plan_mode(
        &self,
        conversation_id: &ConversationId,
        enabled: bool,
    ) -> Result<(), HarnessError> {
        let _ = self.require_mutable_conversation(conversation_id)?;
        self.engine
            .plan_modes()
            .set_enabled(conversation_id, enabled)?;
        if !self
            .product_store
            .list_bindings_for_conversation(conversation_id)?
            .is_empty()
        {
            let _ = self.ensure_conversation_session(conversation_id)?;
        }
        Ok(())
    }

    pub fn subscribe_conversation_stream(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ConversationStreamHandle, HarnessError> {
        let session = self.ensure_conversation_session(conversation_id)?;
        let baseline = session.events.last().map_or(0, |e| e.sequence);
        self.engine.record_conversation_session_binding(
            conversation_id,
            &session.session_id,
            baseline,
        );
        self.engine
            .subscribe_conversation_stream(conversation_id, &session.session_id)
    }

    pub fn conversation_access_state(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ConversationAccessState, HarnessError> {
        let conversation = self.product_store.get_conversation(conversation_id)?;
        let session = self.bound_session(conversation_id)?;
        if let Some(session) = session {
            if self.engine.persistence().is_unreadable(&session) {
                return Ok(ConversationAccessState::ReadOnly(
                    ConversationReadOnlyReason::HistoryUnreadable,
                ));
            }
            recover_missed_for_reading(self.engine, self.product_store, conversation_id, &session)?;
        }
        if conversation.archived {
            return Ok(ConversationAccessState::ReadOnly(
                ConversationReadOnlyReason::ConversationArchived,
            ));
        }
        if let Ok(project) = self.product_store.get_project(&conversation.project_id)
            && project.archive == ProjectArchiveState::Archived
        {
            return Ok(ConversationAccessState::ReadOnly(
                ConversationReadOnlyReason::ProjectArchived,
            ));
        }
        Ok(ConversationAccessState::Writable)
    }

    /// Nothing may go on before the results of all subagents are known that worked at the last exit.
    fn require_recovered(&self, conversation_id: &ConversationId) -> Result<(), HarnessError> {
        match self.bound_session(conversation_id)? {
            Some(session) => {
                recover_missed(self.engine, self.product_store, conversation_id, &session)
            }
            None => Ok(()),
        }
    }

    fn require_mutable_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ProductConversation, HarnessError> {
        let conversation = self.product_store.get_conversation(conversation_id)?;
        match self.conversation_access_state(conversation_id)? {
            ConversationAccessState::Writable => {
                self.require_recovered(conversation_id)?;
                require_readable_workspace(&conversation)?;
                Ok(conversation)
            }
            ConversationAccessState::ReadOnly(ConversationReadOnlyReason::HistoryUnreadable) => {
                Err(HarnessError::HistoryUnreadable)
            }
            ConversationAccessState::ReadOnly(reason) => {
                Err(HarnessError::Agent(reason.user_message().into()))
            }
        }
    }

    pub fn ensure_conversation_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<AgentSession, HarnessError> {
        let conversation = self.product_store.get_conversation(conversation_id)?;
        let target_profile_id = self.effective_profile_id_for_conversation(conversation_id);
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        if let Some(binding) = bindings.first() {
            if let Some(session) = self.engine.find_session(binding.agent_session.as_str())? {
                if session.profile_id == target_profile_id {
                    return Ok(session);
                }
                let migrated = self
                    .engine
                    .rebind_session_profile(&session.session_id, &target_profile_id)?;
                let replacement = AgentSessionBinding {
                    binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
                    conversation_id: conversation.id.clone(),
                    agent_session: AgentSessionRef::new(migrated.session_id.clone())?,
                    profile_id: Some(migrated.profile_id.clone()),
                    revision: ProductRevision::INITIAL,
                };
                self.product_store
                    .replace_binding_for_conversation(replacement)?;
                let baseline = migrated.events.last().map_or(0, |e| e.sequence);
                self.engine.record_conversation_session_binding(
                    &conversation.id,
                    &migrated.session_id,
                    baseline,
                );
                return Ok(migrated);
            }
            let session = self
                .engine
                .create_session(&target_profile_id, Some(conversation.title.clone()))?;
            let replacement = AgentSessionBinding {
                binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
                conversation_id: conversation.id.clone(),
                agent_session: AgentSessionRef::new(session.session_id.clone())?,
                profile_id: Some(session.profile_id.clone()),
                revision: ProductRevision::INITIAL,
            };
            self.product_store
                .replace_binding_for_conversation(replacement)?;
            self.engine.record_conversation_session_binding(
                &conversation.id,
                &session.session_id,
                0,
            );
            return Ok(session);
        }

        let legacy_msgs = self
            .product_store
            .list_legacy_messages_for_conversation(conversation_id)?;
        let mut session = self
            .engine
            .create_session(&target_profile_id, Some(conversation.title.clone()))?;
        if !legacy_msgs.is_empty() {
            let mut hydrated_messages = Vec::with_capacity(legacy_msgs.len());
            let mut hydrated_events = Vec::with_capacity(legacy_msgs.len());
            let mut seq: u64 = 0;
            let mut current_turn_id = String::from("legacy-turn-0");
            let mut has_user = false;
            for (idx, msg) in legacy_msgs.iter().enumerate() {
                let role_lower = msg.role.trim().to_ascii_lowercase();
                if role_lower == "assistant" {
                    hydrated_messages.push(AgentMessage::assistant(msg.content.clone()));
                    seq += 1;
                    hydrated_events.push(AgentEventEnvelope {
                        session_id: session.session_id.clone(),
                        sequence: seq,
                        meta: AgentEventMeta::new(
                            format!("legacy-msg:{seq}:{}", msg.id),
                            "legacy_lilia_db",
                        )
                        .with_turn(current_turn_id.clone()),
                        event: AgentEvent::FinalResponse {
                            turn_id: current_turn_id.clone(),
                            summary: msg.content.clone(),
                            result: None,
                        },
                    });
                } else if role_lower == "system" {
                    hydrated_messages.push(AgentMessage::system(msg.content.clone()));
                } else {
                    has_user = true;
                    current_turn_id = format!("legacy-turn-{idx}");
                    hydrated_messages.push(AgentMessage::user(msg.content.clone()));
                    seq += 1;
                    hydrated_events.push(AgentEventEnvelope {
                        session_id: session.session_id.clone(),
                        sequence: seq,
                        meta: AgentEventMeta::new(
                            format!("legacy-msg:{seq}:{}", msg.id),
                            "legacy_lilia_db",
                        )
                        .with_turn(current_turn_id.clone()),
                        event: AgentEvent::UserMessage {
                            turn_id: current_turn_id.clone(),
                            content: msg.content.clone(),
                            metadata: None,
                        },
                    });
                }
            }
            session = self.engine.append_session_history(
                &session.session_id,
                hydrated_messages,
                hydrated_events,
                has_user,
            )?;
        }
        if let Some(updated) =
            self.fire_session_start_hooks(&session.session_id, conversation_id)?
        {
            session = updated;
        }
        let binding = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            conversation_id: conversation.id.clone(),
            agent_session: AgentSessionRef::new(session.session_id.clone())?,
            profile_id: Some(session.profile_id.clone()),
            revision: ProductRevision::INITIAL,
        };
        self.product_store.record_binding(binding)?;
        Ok(session)
    }

    fn record_hook_notices_in_session(
        &self,
        session_id: &str,
        turn_id: &str,
        event_label: &str,
        notices: Vec<String>,
    ) -> Result<Option<AgentSession>, HarnessError> {
        let cleaned = normalize_hook_notices(notices);
        if cleaned.is_empty() {
            return Ok(None);
        }
        let session = self.engine.get_session(session_id)?;
        let mut seq = session.next_event_sequence;
        let mut messages = Vec::with_capacity(cleaned.len());
        let mut events = Vec::with_capacity(cleaned.len());
        for text in cleaned {
            seq = seq.saturating_add(1);
            let mut hook_msg = AgentMessage::system(text.clone());
            hook_msg.metadata = Some(serde_json::json!({
                AGENT_MESSAGE_CONTEXT_PLACEMENT_META: ContextInjectionPlacement::Trailing.as_str(),
            }));
            // A turn can only resume while the call it waits for is the last message.
            if event_label != PERMISSION_REQUEST_LABEL {
                messages.push(hook_msg);
            }
            events.push(AgentEventEnvelope {
                session_id: session_id.to_owned(),
                sequence: seq,
                meta: AgentEventMeta::new(
                    format!("hook:{event_label}:{}", Uuid::new_v4()),
                    "lilia.hooks",
                )
                .with_turn(turn_id.to_owned()),
                event: AgentEvent::ContextInjected {
                    turn_id: turn_id.to_owned(),
                    text,
                    provenance: ContextProvenance::new(
                        "lilia.hooks",
                        "hook",
                        event_label,
                        event_label,
                    ),
                    placement: ContextInjectionPlacement::Trailing,
                },
            });
        }
        self.engine
            .append_session_history(session_id, messages, events, false)
            .map(Some)
    }

    fn fire_session_start_hooks(
        &self,
        session_id: &str,
        conversation_id: &ConversationId,
    ) -> Result<Option<AgentSession>, HarnessError> {
        let hooks = self.engine.hook_engine(session_id)?;
        let outcome = hooks.run_session_start(
            session_id,
            serde_json::json!({ "task_id": conversation_id.as_str() }),
        )?;
        let mut notices = normalize_hook_notices(outcome.injected_messages);
        match outcome.decision {
            HookDecisionKind::Deny => Err(HarnessError::Agent(format_hook_denial_reason(
                outcome.reason,
                &notices,
                "session_start denied by lifecycle hook",
            ))),
            HookDecisionKind::Ask => Err(HarnessError::Agent(format_hook_denial_reason(
                outcome.reason,
                &notices,
                "session_start hook requires approval",
            ))),
            HookDecisionKind::Allow => {
                if let Some(reason) = outcome
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    && !notices.iter().any(|n| n == reason)
                {
                    notices.push(reason.to_owned());
                }
                self.record_hook_notices_in_session(
                    session_id,
                    "session-start",
                    "SessionStart",
                    notices,
                )
            }
        }
    }

    fn fire_turn_end_hooks_with_stop_feedback(
        &self,
        session_id: &str,
        turn_id: &str,
        status: &AgentRunStatus,
    ) -> Result<(Vec<String>, Option<String>), HarnessError> {
        let hooks = match self.engine.hook_engine(session_id) {
            Ok(engine) => engine,
            Err(err) => {
                let _ = self.record_hook_notices_in_session(
                    session_id,
                    turn_id,
                    "TurnEnd",
                    vec![format!("turn_end hook load failed: {err}")],
                );
                return Err(err);
            }
        };
        let outcome = match hooks.run_turn_end(
            session_id,
            turn_id,
            serde_json::json!({ "status": format!("{status:?}") }),
        ) {
            Ok(outcome) => outcome,
            Err(err) => {
                let _ = self.record_hook_notices_in_session(
                    session_id,
                    turn_id,
                    "TurnEnd",
                    vec![format!("turn_end hook failed: {err}")],
                );
                return Err(HarnessError::from(err));
            }
        };
        let mut notices = normalize_hook_notices(outcome.injected_messages);
        match outcome.decision {
            HookDecisionKind::Deny => {
                let reason = format_hook_denial_reason(
                    outcome.reason,
                    &notices,
                    "turn_end denied by lifecycle hook",
                );
                let _ = self.record_hook_notices_in_session(
                    session_id,
                    turn_id,
                    "TurnEnd",
                    vec![reason.clone()],
                );
                Err(HarnessError::Agent(reason))
            }
            HookDecisionKind::Ask => {
                let reason = outcome
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .unwrap_or("turn_end hook requires approval")
                    .to_owned();
                if !notices.iter().any(|n| n == &reason) {
                    notices.push(reason);
                }
                let _ = self.record_hook_notices_in_session(
                    session_id,
                    turn_id,
                    "TurnEnd",
                    notices.clone(),
                );
                Ok((notices, None))
            }
            HookDecisionKind::Allow => {
                if let Some(reason) = outcome
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    && !notices.iter().any(|n| n == reason)
                {
                    notices.push(reason.to_owned());
                }
                let stop_outcome = match hooks.run_stop(
                    Some(session_id),
                    Some(turn_id),
                    serde_json::json!({ "status": format!("{status:?}") }),
                ) {
                    Ok(stop) => stop,
                    Err(err) => {
                        let _ = self.record_hook_notices_in_session(
                            session_id,
                            turn_id,
                            "Stop",
                            vec![format!("stop hook failed: {err}")],
                        );
                        return Err(HarnessError::from(err));
                    }
                };
                notices.extend(normalize_hook_notices(stop_outcome.injected_messages));
                if let Some(reason) = stop_outcome
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    && !notices.iter().any(|n| n == reason)
                {
                    notices.push(reason.to_owned());
                }
                if *status == AgentRunStatus::Completed
                    && stop_outcome.decision == HookDecisionKind::Deny
                {
                    let reason = format_hook_denial_reason(
                        stop_outcome.reason,
                        &notices,
                        "stop blocked by lifecycle hook",
                    );
                    let _ = self.record_hook_notices_in_session(
                        session_id,
                        turn_id,
                        "Stop",
                        vec![reason.clone()],
                    );
                    return Ok((notices, Some(reason)));
                }
                if matches!(
                    stop_outcome.decision,
                    HookDecisionKind::Deny | HookDecisionKind::Ask
                ) {
                    let fallback = if stop_outcome.decision == HookDecisionKind::Deny {
                        "stop denied by lifecycle hook"
                    } else {
                        "stop hook requires approval"
                    };
                    let reason = format_hook_denial_reason(stop_outcome.reason, &notices, fallback);
                    let _ = self.record_hook_notices_in_session(
                        session_id,
                        turn_id,
                        "Stop",
                        vec![reason.clone()],
                    );
                    return Err(HarnessError::Agent(reason));
                }
                let _ = self.record_hook_notices_in_session(
                    session_id,
                    turn_id,
                    "TurnEnd",
                    notices.clone(),
                );
                Ok((notices, None))
            }
        }
    }

    fn fire_turn_end_hooks(
        &self,
        session_id: &str,
        turn_id: &str,
        status: &AgentRunStatus,
    ) -> Result<Vec<String>, HarnessError> {
        let (notices, _) =
            self.fire_turn_end_hooks_with_stop_feedback(session_id, turn_id, status)?;
        Ok(notices)
    }

    fn fire_notification_hook(&self, session_id: &str, message: &str) {
        if let Ok(hooks) = self.engine.hook_engine(session_id) {
            let _ = hooks.run_notification(Some(session_id), message);
        }
    }

    fn notify_turn_status_if_needed(&self, session_id: &str, status: &AgentRunStatus) {
        match status {
            AgentRunStatus::WaitingApproval => {
                self.fire_notification_hook(session_id, "Agent turn waiting for approval");
            }
            AgentRunStatus::WaitingInteraction => {
                self.fire_notification_hook(session_id, "Agent turn waiting for user interaction");
            }
            AgentRunStatus::Failed => {
                self.fire_notification_hook(session_id, "Agent turn failed");
            }
            _ => {}
        }
    }

    fn apply_terminal_turn_end_hooks(
        &self,
        session_id: &str,
        turn_id: &str,
        result: &mut AgentRunResult,
    ) -> Result<(), HarnessError> {
        if is_terminal_run_status(&result.status) {
            let notices = self.fire_turn_end_hooks(session_id, turn_id, &result.status)?;
            for notice in notices {
                result.messages.push(AgentMessage::system(notice));
            }
        }
        Ok(())
    }

    /// Waits for the background subagents of such turns once the agent has nothing else to do, and
    /// turns their results into the prompt that continues its turn.
    fn background_results_prompt(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
    ) -> Option<String> {
        let manager = self.engine.subagent_manager();
        let turns = manager.turns_of(session_id);
        let cancel_generation = self.engine.session_cancel_generation(session_id);
        let is_cancelled = || {
            self.is_turn_over(conversation_id)
                || self.engine.session_cancel_generation(session_id) != cancel_generation
        };
        let (mut finished, running) =
            manager.wait_background(session_id, &[], Some(Duration::ZERO), &|| false);
        if finished.is_empty() && running.is_empty() {
            return None;
        }
        if finished.is_empty() {
            self.engine
                .push_conversation_status_note(conversation_id, "正在等待后台子代理完成...");
            finished = manager
                .wait_background(session_id, &[], None, &is_cancelled)
                .0;
        }
        if is_cancelled() {
            manager.put_back(turns, finished);
            return None;
        }
        if finished.is_empty() {
            return None;
        }
        manager.flush_pending_parent_events(session_id);
        let (finished, not_noted): (Vec<_>, _) = finished
            .into_iter()
            .partition(|run| manager.note_delivered(run));
        manager.put_back(turns, not_noted);
        if finished.is_empty() {
            return None;
        }
        let reports: Vec<String> = finished
            .iter()
            .map(|run| {
                let body = if run.output.trim().is_empty() {
                    &run.summary
                } else {
                    &run.output
                };
                format!(
                    "<subagent-result id=\"{}\" role=\"{}\" status=\"{:?}\">\n{body}\n</subagent-result>",
                    run.subagent_id, run.role, run.status
                )
            })
            .collect();
        Some(format!(
            "Background subagents finished. Review their results and continue the user's request.\n\n{}",
            reports.join("\n\n")
        ))
    }

    /// Settles a turn resumed from an approval or interaction, continuing it when a `Stop` hook
    /// asks for more work, exactly like an uninterrupted turn.
    fn finish_resumed_turn(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
        turn_id: &str,
        mut result: AgentRunResult,
    ) -> Result<AgentRunResult, HarnessError> {
        if result.status != AgentRunStatus::Completed {
            self.apply_terminal_turn_end_hooks(session_id, turn_id, &mut result)?;
            return Ok(result);
        }
        let (notices, stop_feedback) =
            self.fire_turn_end_hooks_with_stop_feedback(session_id, turn_id, &result.status)?;
        if self.is_turn_over(conversation_id) {
            result
                .messages
                .extend(notices.into_iter().map(AgentMessage::system));
            return Ok(result);
        }
        if let Some(feedback) = stop_feedback {
            let session = self.ensure_conversation_session(conversation_id)?;
            return self.run_turn_loop(
                conversation_id,
                session,
                stop_feedback_prompt(&feedback),
                Vec::new(),
                None,
                self.turn_after(conversation_id, turn_id),
                1,
                None,
            );
        }
        if let Some(prompt) = self.background_results_prompt(conversation_id, session_id) {
            let session = self.ensure_conversation_session(conversation_id)?;
            let next = self.turn_after(conversation_id, turn_id);
            return self.run_turn_loop(
                conversation_id,
                session,
                prompt,
                Vec::new(),
                None,
                next,
                0,
                None,
            );
        }
        for notice in notices {
            result.messages.push(AgentMessage::system(notice));
        }
        Ok(result)
    }

    pub fn run_conversation_prompt(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        self.run_conversation_prompt_with_parts(conversation_id, prompt, Vec::new())
    }

    /// Runs a prompt nobody is watching as the turn `turn_id`, in the mode and with the cost its
    /// run allows. If it fails, also returns the mode it worked in, unless it may have changed
    /// something or would only fail again.
    pub(crate) fn run_unattended_prompt(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        turn_id: String,
        mode: ModeOfRun,
        cost_limit: Option<RunCostLimit>,
    ) -> (
        Result<AgentRunResult, HarnessError>,
        Option<LiliaPermissionMode>,
    ) {
        // What follows is kept per conversation, so it must not reach the turn before.
        let place = self.enter(conversation_id, &turn_id);
        if let Ok(Some(session)) = self.bound_session(conversation_id) {
            self.engine.hook_effects().take(&session);
        }
        let mut worked_in = None;
        let result = self.run_unattended_turn(
            conversation_id,
            prompt,
            turn_id,
            mode,
            cost_limit,
            &mut worked_in,
        );
        let can_pass = matches!(&result, Err(error) if is_passing_failure(error));
        let retry_in = worked_in.filter(|_| {
            can_pass && {
                self.note_effects(conversation_id, None, &place.turn.id());
                !self.engine.conversation_turns().has_effect(conversation_id)
            }
        });
        (result, retry_in)
    }

    fn run_unattended_turn(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        turn_id: String,
        mode: ModeOfRun,
        cost_limit: Option<RunCostLimit>,
        worked_in: &mut Option<LiliaPermissionMode>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.unless_turn_over(conversation_id)?;
        let run = self.run_of_turn(conversation_id, &turn_id)?;
        let run = run.ok_or_else(stopped)?;
        let _unattended = self
            .engine
            .subagent_manager()
            .mark_unattended(conversation_id.as_str());
        self.unless_waiting(conversation_id)?;
        let mode = self.take_mode_of_run(conversation_id, &turn_id, &run, mode, false)?;
        self.seed_conversation_cost(conversation_id);
        let _limit =
            cost_limit.map(|limit| self.engine.limit_run_cost(conversation_id.as_str(), limit));
        let sent = SentMessage::of_run(&turn_id);
        let result =
            self.run_message_as_turn(conversation_id, prompt, Vec::new(), None, turn_id, sent);
        let has_failed = match &result {
            Ok(result) => result.status == AgentRunStatus::Failed,
            Err(error) => !is_cost_refusal(&error.to_string()),
        };
        *worked_in = self.engine.permission_modes().mode_of_run(conversation_id);
        // Being stopped can make it fail in many ways.
        if has_failed && self.is_turn_over(conversation_id) {
            return Err(stopped());
        }
        mode.keep_while_waiting(&result);
        result
    }

    pub fn run_conversation_prompt_with_parts(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.run_conversation_prompt_with_editor(
            conversation_id,
            prompt,
            parts,
            None,
            new_turn_id(),
        )
    }

    pub fn run_conversation_prompt_with_editor(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        turn_id: String,
    ) -> Result<AgentRunResult, HarnessError> {
        self.unless_stopped(conversation_id)?;
        self.run_wanted_prompt(conversation_id, prompt, parts, editor, turn_id)
    }

    /// A stop from now on leaves the prompt in the conversation, unless a hook refuses it.
    pub(crate) fn run_wanted_prompt(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        turn_id: String,
    ) -> Result<AgentRunResult, HarnessError> {
        let _place = self.enter(conversation_id, &turn_id);
        self.admit_message(conversation_id)?;
        self.run_prompt_as_turn(conversation_id, prompt, parts, editor, turn_id)
    }

    /// Runs a message that may be sent again because its sender got no reply, as the turn `turn_id`.
    /// `None` if it already is in the conversation. An error means that it is not.
    pub(crate) fn run_sent_prompt(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        turn_id: String,
    ) -> Result<Option<AgentRunStatus>, HarnessError> {
        if self.is_taken(conversation_id, &turn_id, prompt)? {
            return Ok(None);
        }
        let _place = self.enter(conversation_id, &turn_id);
        if self.is_taken(conversation_id, &turn_id, prompt)? {
            return Ok(None);
        }
        self.admit_message(conversation_id)?;
        let run =
            self.run_prompt_as_turn(conversation_id, prompt, Vec::new(), None, turn_id.clone());
        match run {
            Ok(run) => Ok(Some(run.status)),
            Err(err) if !self.is_recorded(conversation_id, &turn_id) => Err(err),
            Err(err) if err.is_cancelled() => Ok(Some(AgentRunStatus::Cancelled)),
            Err(_) => Ok(Some(AgentRunStatus::Failed)),
        }
    }

    fn is_recorded(&self, conversation_id: &ConversationId, id: &str) -> bool {
        let session = self.current_session(conversation_id).ok().flatten();
        session.is_some_and(|session| sent_message::has_message(&session, id))
    }

    fn is_taken(
        &self,
        conversation_id: &ConversationId,
        id: &str,
        prompt: &str,
    ) -> Result<bool, HarnessError> {
        let Some(session) = self.current_session(conversation_id)? else {
            return Ok(false);
        };
        if sent_message::differs(&session, id, prompt) {
            return Err(HarnessError::MessageIdInUse);
        }
        Ok(sent_message::has_message(&session, id))
    }

    fn current_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Option<AgentSession>, HarnessError> {
        match self.bound_session(conversation_id)? {
            Some(session_id) => self.engine.find_session(&session_id),
            None => Ok(None),
        }
    }

    /// A message of the user begins a turn, which works in the mode of the user again.
    fn admit_message(&self, conversation_id: &ConversationId) -> Result<(), HarnessError> {
        self.unless_waiting(conversation_id)?;
        self.end_mode_of_run(conversation_id)
    }

    /// The agent takes nothing but an answer then.
    fn unless_waiting(&self, conversation_id: &ConversationId) -> Result<(), HarnessError> {
        if self.is_waiting(conversation_id) {
            return Err(HarnessError::AnswerFirst);
        }
        Ok(())
    }

    fn is_waiting(&self, conversation_id: &ConversationId) -> bool {
        let approvals = self.conversation_pending_approvals(conversation_id);
        let questions = self.conversation_pending_interactions(conversation_id);
        approvals.is_ok_and(|approvals| !approvals.is_empty())
            || questions.is_ok_and(|questions| !questions.is_empty())
    }

    /// Leaves a message in the conversation that was stopped before it got there.
    pub(crate) fn record_stopped_prompt(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        turn_id: String,
    ) -> Result<(), HarnessError> {
        let stopped = self.renewed().since(StopMark::BEFORE_ALL);
        if !stopped.is_stopped(conversation_id) {
            return Ok(());
        }
        match stopped.run_wanted_prompt(conversation_id, prompt, parts, editor, turn_id) {
            Err(err) if !err.is_cancelled() => Err(err),
            _ => Ok(()),
        }
    }

    fn run_prompt_as_turn(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        turn_id: String,
    ) -> Result<AgentRunResult, HarnessError> {
        let sent = SentMessage::new(&turn_id);
        self.run_message_as_turn(conversation_id, prompt, parts, editor, turn_id, sent)
    }

    fn run_message_as_turn(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        turn_id: String,
        sent: SentMessage,
    ) -> Result<AgentRunResult, HarnessError> {
        self.require_mutable_conversation(conversation_id)?;
        if prompt.trim().is_empty() && parts.is_empty() {
            return Err(HarnessError::Agent("task prompt must not be empty".into()));
        }
        // A step of a workflow run works in the mode of its run.
        let modes = self.engine.permission_modes();
        if modes.mode_of_run(conversation_id).is_none() {
            self.pin_permission_mode(conversation_id)?;
        }
        let mut session = self.ensure_conversation_session(conversation_id)?;
        let ws_for_prompt = self
            .engine
            .resolve_effective_workspace(Some(&session.session_id));
        let mut effective_prompt =
            self.prepare_slash_skill_prompt(&session.session_id, ws_for_prompt.as_deref(), prompt);
        let is_skill = effective_prompt != prompt;
        let asked = sent.typed.clone().unwrap_or_else(|| prompt.to_owned());
        let hooks_for_prompt = self.engine.hook_engine(&session.session_id)?;
        let prompt_hook = hooks_for_prompt.run_user_prompt_submit(
            Some(&session.session_id),
            None,
            &effective_prompt,
        )?;
        let mut is_rewritten_by_hook = false;
        let mut prompt_notices = normalize_hook_notices(prompt_hook.injected_messages);
        match prompt_hook.decision {
            HookDecisionKind::Deny | HookDecisionKind::Ask => {
                let fallback = if prompt_hook.decision == HookDecisionKind::Deny {
                    "user_prompt_submit denied by lifecycle hook"
                } else {
                    "user_prompt_submit hook requires approval"
                };
                return Err(HarnessError::Agent(format_hook_denial_reason(
                    prompt_hook.reason,
                    &prompt_notices,
                    fallback,
                )));
            }
            HookDecisionKind::Allow => {
                if let Some(modified) = prompt_hook.modified_input
                    && let Some(rewritten) = modified
                        .get("prompt")
                        .and_then(|v| v.as_str())
                        .or_else(|| modified.as_str())
                {
                    let trimmed = rewritten.trim();
                    if !trimmed.is_empty() {
                        is_rewritten_by_hook = rewritten != effective_prompt;
                        effective_prompt = rewritten.to_owned();
                    }
                }
                if let Some(reason) = prompt_hook
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    && !prompt_notices.iter().any(|n| n == reason)
                {
                    prompt_notices.push(reason.to_owned());
                }
                if !prompt_notices.is_empty()
                    && let Ok(Some(updated)) = self.record_hook_notices_in_session(
                        &session.session_id,
                        "user-prompt-submit",
                        "UserPromptSubmit",
                        prompt_notices,
                    )
                {
                    session = updated;
                }
            }
        }
        let mut sent = sent.or_rewritten(effective_prompt != prompt);
        // A hook may have taken out what must not get into the log.
        if is_rewritten_by_hook {
            sent.typed = None;
        } else if is_skill {
            sent.typed = Some(prompt.to_owned());
        }
        if !effective_prompt.trim().is_empty() {
            let _ = self.auto_title_conversation_if_default(conversation_id, &effective_prompt);
        }
        self.track_run(conversation_id, None, |servers| {
            if let Err(err) = servers {
                self.record_unanswered_prompt(
                    conversation_id,
                    &turn_id,
                    &effective_prompt,
                    &parts,
                    editor.as_ref(),
                    &sent,
                );
                return Err(err);
            }
            let failed = self
                .engine
                .mcp()
                .news_of_failures(conversation_id, &session.session_id);
            if !failed.is_empty() {
                let notice = format!(
                    "没有启动的 MCP 服务：{}。可以在设置中查看原因并重新连接。",
                    failed.join("、")
                );
                if let Some(updated) = self.record_hook_notices_in_session(
                    &session.session_id,
                    "mcp-servers",
                    "McpServers",
                    vec![notice],
                )? {
                    session = updated;
                }
            }
            self.run_turn_loop(
                conversation_id,
                session,
                effective_prompt,
                parts,
                editor,
                turn_id,
                0,
                Some((sent, asked)),
            )
        })
    }

    /// Keeps the run state current while `run` works. One that is `resuming` a turn answers a request
    /// of it; when such an answer is refused, the turn is still what the log says.
    /// `run` gets an error if it was cancelled before it began.
    fn track_run(
        &self,
        conversation_id: &ConversationId,
        resuming: Option<&str>,
        run: impl FnOnce(Result<(), HarnessError>) -> Result<AgentRunResult, HarnessError>,
    ) -> Result<AgentRunResult, HarnessError> {
        let limits = match resuming {
            Some(turn_id) => self.limits_of_run(conversation_id, turn_id)?,
            None => None,
        };
        let (mode, _limit) = limits.unzip();
        let resuming = resuming.is_some();
        self.clear_interruption(conversation_id);
        let _ = self.product_store.set_failure_seen(conversation_id, false);
        let _ = self
            .product_store
            .touch_conversation(conversation_id, now_unix_ms());
        let active = self.engine.run_states().start(conversation_id, resuming);
        let is_stopped = || self.is_turn_over(conversation_id);
        let mcp = self.engine.mcp();
        let servers = self.bound_session(conversation_id).and_then(|session| {
            let is_ready = !is_stopped()
                && session.is_none_or(|id| mcp.start_for_run(conversation_id, &id, &is_stopped));
            is_ready.then_some(()).ok_or(HarnessError::Cancelled {
                reason: "cancelled before the turn began".into(),
                partial_output: None,
            })
        });
        let result = run(servers);
        let logged = result
            .is_err()
            .then(|| self.logged_run_state(conversation_id).ok()?)
            .flatten();
        // Before the state changes, because that makes the lists refresh.
        let _ = self
            .product_store
            .touch_conversation(conversation_id, now_unix_ms());
        if let Some(mode) = mode {
            mode.keep_while_waiting(&result);
        }
        let state = match logged {
            Some(ConversationRunState::WaitingUser) => ConversationRunState::WaitingUser,
            Some(state) if resuming && state != ConversationRunState::Running => state,
            _ => ConversationRunState::after_run(&result),
        };
        if state == ConversationRunState::Failed {
            let _ = self.product_store.set_failure_seen(conversation_id, false);
        }
        active.finish(state);
        result
    }

    /// The run that wanted the turn, if it goes on.
    fn run_of_turn(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<Option<ProductWorkflowRun>, HarnessError> {
        let Some(store) = self.engine.product_store() else {
            return Ok(None);
        };
        let run = store.active_run_in_conversation(conversation_id)?;
        Ok(run.filter(|run| {
            // Older versions did not record the turn, but only one could wait there.
            let step = run.steps.last();
            step.is_some_and(|step| step.turn_id.as_deref().is_none_or(|turn| turn == turn_id))
        }))
    }

    /// Ends the turn of a run that is to go on if its agent cannot work any more: another one with
    /// other tools would take its place.
    fn unless_agent_is_gone(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<(), HarnessError> {
        let Some(run) = self.run_of_turn(conversation_id, turn_id)? else {
            return Ok(());
        };
        let step = self.agent_step_of(&run)?;
        let id = run.steps.last().map_or("", |step| &step.step_id);
        let Err(problem) = profile_of(self.engine, run.agent_of(id, &step)) else {
            return Ok(());
        };
        let message = problem.user_message();
        if let Some(session_id) = self.bound_session(conversation_id)? {
            let subagents = self.engine.subagent_manager();
            subagents.abort_for_parent(&session_id, StartedBy::Runs)?;
            self.engine
                .fail_waiting_turn(&session_id, turn_id, (AGENT_IS_GONE, message));
        }
        Err(HarnessError::Agent(message.into()))
    }

    /// The step that is last in the run, an empty one if it is not known.
    fn agent_step_of(&self, run: &ProductWorkflowRun) -> Result<AgentStep, HarnessError> {
        let store = self.engine.product_store();
        let definition = store.map(|store| store.get_workflow_definition(run));
        let definition = definition.transpose()?.flatten();
        let step = run.steps.last().zip(definition.as_ref());
        let step = step.and_then(|(last, definition)| definition.step(&last.step_id));
        Ok(match step.map(|step| &step.action) {
            Some(WorkflowAction::Agent(action)) => action.clone(),
            _ => AgentStep::default(),
        })
    }

    /// The mode of the conversation counts unless the user chose another for the step.
    fn at_most_that_of_conversation(
        &self,
        conversation_id: &ConversationId,
        mut mode: ModeOfRun,
    ) -> ModeOfRun {
        if mode.wanted.is_none() {
            let own = self.conversation_lilia_permission_mode(conversation_id);
            mode.at_most = Some(mode.at_most.map_or(own, |at_most| own.at_most(at_most)));
        }
        mode
    }

    /// Until the guard is dropped, the conversation is in the mode of the run that wants the turn.
    /// What the user lowered for the step before counts, also after a restart.
    fn take_mode_of_run(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        run: &ProductWorkflowRun,
        mode: ModeOfRun,
        goes_on: bool,
    ) -> Result<RunPermissionGuard, HarnessError> {
        let subagents = self.engine.subagent_manager();
        subagents.note_automation(conversation_id.as_str(), run.workflow_id.as_str());
        let mode = self.at_most_that_of_conversation(conversation_id, mode);
        let modes = self.engine.permission_modes();
        let guard = if goes_on {
            modes.go_on_in_mode_of_run(conversation_id, mode)
        } else {
            modes.take_mode_of_run(conversation_id, mode)
        };
        let store = self.engine.product_store();
        let lowered = store.map(|store| store.workflow_mode_limit(conversation_id, turn_id));
        if let Some(lowered) = lowered.transpose()?.flatten() {
            let lowered = LiliaPermissionMode::from_str_lossy(&lowered).unwrap_or_default();
            modes.limit_mode_of_run(conversation_id, lowered);
        }
        Ok(guard)
    }

    /// A turn that no run wants is to begin, which it cannot while another one waits.
    fn end_mode_of_run(&self, conversation_id: &ConversationId) -> Result<(), HarnessError> {
        if self.logged_run_state(conversation_id)? != Some(ConversationRunState::WaitingUser) {
            let modes = self.engine.permission_modes();
            modes.end_mode_of_run(conversation_id);
        }
        Ok(())
    }

    /// If a workflow wanted the turn that goes on: how it may work, and what it may still cost.
    fn limits_of_run(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<Option<(RunPermissionGuard, Option<RunLimitGuard>)>, HarnessError> {
        let run = self.run_of_turn(conversation_id, turn_id)?;
        let last = run.as_ref().and_then(|run| run.steps.last());
        let Some((run, last)) = run.as_ref().zip(last) else {
            return Ok(None);
        };
        let step = self.agent_step_of(run)?;
        let agent = run.agent_of(&last.step_id, &step);
        let mode = mode_of_step(self.engine, run, &step, agent);
        let mode = self.take_mode_of_run(conversation_id, turn_id, run, mode, true)?;
        let cost = run.cost_limit_cents.map(|cents| {
            self.seed_conversation_cost(conversation_id);
            let earlier = run.steps.iter().rev().skip(1);
            let earlier: u64 = earlier.filter_map(|step| step.cost).sum();
            let own = self.spent_micro_usd(conversation_id).unwrap_or(0);
            let before = earlier + own.saturating_sub(last.cost_before.unwrap_or(own));
            let left = cents
                .saturating_mul(MICRO_USD_PER_CENT)
                .saturating_sub(before);
            let limit = RunCostLimit {
                left_usd: left as f64 / 1e6,
                of_run_usd: cents as f64 / 100.0,
            };
            let id = conversation_id.as_str();
            self.engine.limit_run_cost(id, limit)
        });
        Ok(Some((mode, cost)))
    }

    /// What the conversation cost until now. `None` if that cannot be read.
    pub(crate) fn spent_micro_usd(&self, conversation_id: &ConversationId) -> Option<u64> {
        let spent = spent_usd(self.engine, conversation_id).ok()?;
        Some((spent * 1e6).round() as u64)
    }

    /// Stops a turn of a conversation, also one that waits for the user or did not begin yet, but
    /// no other one. Versions that did not record `turn_id` had only one there.
    pub(crate) fn end_turn(
        &self,
        conversation_id: &ConversationId,
        turn_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        let turns = self.engine.conversation_turns();
        if let Some(turn_id) = turn_id
            && let Some(_others_wait) = turns.end(conversation_id, turn_id)
        {
            if let Some(session_id) = self.bound_session(conversation_id)? {
                self.engine.interrupt_turn_of_run(&session_id)?;
            }
            return Ok(());
        }
        let place = turn_id.map_or_else(new_turn_id, str::to_owned);
        let Some(_turn) = turns.try_enter(conversation_id, &place) else {
            return Ok(());
        };
        let states = self.engine.run_states();
        let session_id = self.bound_session(conversation_id)?;
        let Some(session_id) = session_id
            .filter(|_| states.state(conversation_id) == ConversationRunState::WaitingUser)
        else {
            return Ok(());
        };
        let mut waiting = open_and_waiting_turns(&self.engine.get_session(&session_id)?);
        if turn_id.is_none_or(|turn| waiting.iter().any(|one| one == turn)) {
            waiting.retain(|one| turn_id.is_none_or(|turn| one == turn));
            let subagents = self.engine.subagent_manager();
            subagents.abort_for_parent(&session_id, StartedBy::Runs)?;
            let _ =
                self.engine
                    .close_turns(&session_id, &waiting, "The user ended the workflow run.");
            self.engine
                .permission_modes()
                .end_mode_of_run(conversation_id);
            states.settle(conversation_id, Some(ConversationRunState::Idle));
        }
        Ok(())
    }

    pub(crate) fn bound_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Option<String>, HarnessError> {
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let session = bindings.first().map(|binding| &binding.agent_session);
        Ok(session.map(|session| session.as_str().to_owned()))
    }

    /// Keeps a message whose turn was cancelled before it was recorded.
    fn record_unanswered_prompt(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        prompt: &str,
        parts: &[AgentContentPart],
        editor: Option<&EditorContext>,
        sent: &SentMessage,
    ) {
        let session = self.current_session(conversation_id).ok().flatten();
        let Some(session) = session.filter(|session| !has_message_of(session, turn_id)) else {
            return;
        };
        let mut metadata = serde_json::Map::new();
        if let Some(editor) = editor.and_then(|editor| serde_json::to_value(editor).ok()) {
            metadata.insert(EDITOR_CONTEXT_META.into(), editor);
        }
        if !parts.is_empty() {
            metadata.insert("attachment_parts".into(), serde_json::json!(parts));
        }
        let mut metadata = (!metadata.is_empty()).then_some(serde_json::Value::Object(metadata));
        sent.note_in(turn_id, &mut metadata);
        let event = AgentEventEnvelope {
            session_id: session.session_id.clone(),
            sequence: session.next_event_sequence.saturating_add(1),
            meta: AgentEventMeta::new(format!("unanswered:{turn_id}"), "lilia.harness")
                .with_turn(turn_id),
            event: AgentEvent::UserMessage {
                turn_id: turn_id.to_owned(),
                content: prompt.to_owned(),
                metadata,
            },
        };
        let session_id = &session.session_id;
        if self
            .engine
            .append_session_history(session_id, Vec::new(), vec![event], false)
            .is_ok()
        {
            let turns = [turn_id.to_owned()];
            let _ = self
                .engine
                .close_turns(session_id, &turns, "cancelled before the turn began");
        }
    }

    fn clear_interruption(&self, conversation_id: &ConversationId) {
        if let Ok(mut conversation) = self.product_store.get_conversation(conversation_id)
            && conversation.interrupted_at.take().is_some()
        {
            let expected = conversation.revision.into();
            let _ = self
                .product_store
                .update_conversation(conversation, expected);
        }
    }

    fn logged_run_state(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Option<ConversationRunState>, HarnessError> {
        let session = self.current_session(conversation_id)?;
        Ok(session.and_then(|session| ConversationRunState::from_session(&session)))
    }

    /// The id of a turn that goes on with the work of `turn_id`.
    fn turn_after(&self, conversation_id: &ConversationId, turn_id: &str) -> String {
        let next = new_turn_id();
        // If that is not recorded, nobody knows after an exit how the step of a workflow went.
        let _ = self
            .product_store
            .follow_workflow_turn(conversation_id, turn_id, &next);
        self.engine
            .conversation_turns()
            .follow(conversation_id, turn_id, &next);
        next
    }

    /// `sent` is the prompt if the user wrote it, with what the user typed.
    #[allow(clippy::too_many_arguments)]
    fn run_turn_loop(
        &self,
        conversation_id: &ConversationId,
        mut session: AgentSession,
        mut effective_prompt: String,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        mut turn_id: String,
        mut stop_continuations: usize,
        sent: Option<(SentMessage, String)>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.seed_conversation_cost(conversation_id);
        let (mut sent, asked) = sent.unzip();
        // Chosen once, so that a retry, a compaction and what the agent goes on to do keep them.
        let asked = asked.as_deref().unwrap_or_default();
        let mut memories = (self.engine).provided_memories(&session, asked, sent.as_ref());
        let mut incoming_text = effective_prompt.clone();
        let attached = editor.iter().map(|editor| &editor.text);
        for text in attached.chain(memories.injections.iter().map(|it| &it.text)) {
            incoming_text.push('\n');
            incoming_text.push_str(text);
        }
        let incoming_message = AgentMessage::user(incoming_text).with_parts(parts.clone());
        let mut effective_parts = parts;
        let permission_mode =
            self.effective_mutsuki_permission_mode_for_conversation(conversation_id);
        let reasoning_effort = self.conversation_reasoning_effort(conversation_id);
        let mut overflow_compaction_attempts = 0usize;
        const MAX_OVERFLOW_COMPACTION_ATTEMPTS: usize = 2;
        let mut inject_plan_exit_reminder = !self.is_conversation_plan_mode(conversation_id)
            && self
                .engine
                .plan_modes()
                .take_pending_exit_reminder(conversation_id);

        let compacted = self.maybe_auto_compact_before_turn(
            conversation_id,
            &mut session,
            Some(&incoming_message),
        );
        if let Err(err) = compacted {
            if err.is_cancelled()
                && let Some(sent) = &sent
            {
                self.record_unanswered_prompt(
                    conversation_id,
                    &turn_id,
                    &effective_prompt,
                    &effective_parts,
                    editor.as_ref(),
                    sent,
                );
            }
            return Err(err);
        }

        loop {
            let base_prefix_injections =
                self.base_prefix_injections_for_conversation(&session, conversation_id);
            let mut user_message =
                AgentMessage::user(&effective_prompt).with_parts(effective_parts.clone());
            let mut prefix_injections = base_prefix_injections;
            prefix_injections.extend(self.engine.principle_injections(&session));
            if let Some(reminder) = self.engine.todos().unfinished_reminder(conversation_id) {
                prefix_injections.push(AgentMessageContextInjection {
                    source_kind: CONTEXT_SOURCE_PROMPT.to_owned(),
                    text: reminder,
                    source_id: "rules.todo_list".to_owned(),
                    placement: ContextInjectionPlacement::Trailing,
                });
            }
            if self.is_conversation_plan_mode(conversation_id) {
                self.engine.plan_modes().mark_active_turn(conversation_id);
                prefix_injections.push(AgentMessageContextInjection {
                    source_kind: CONTEXT_SOURCE_PROMPT.to_owned(),
                    text: plan_mode_active_reminder().to_owned(),
                    source_id: "rules.plan_mode.active".to_owned(),
                    placement: ContextInjectionPlacement::Trailing,
                });
            } else if std::mem::take(&mut inject_plan_exit_reminder) {
                prefix_injections.push(AgentMessageContextInjection {
                    source_kind: CONTEXT_SOURCE_PROMPT.to_owned(),
                    text: plan_mode_exited_reminder().to_owned(),
                    source_id: "rules.plan_mode.exited".to_owned(),
                    placement: ContextInjectionPlacement::Trailing,
                });
            }
            prefix_injections.extend(memories.injections.iter().cloned());
            prefix_injections.extend(editor.as_ref().map(EditorContext::injection));
            let mut meta_map = serde_json::Map::new();
            if let Some(editor) = editor.as_ref().filter(|_| sent.is_some())
                && let Ok(editor) = serde_json::to_value(editor)
            {
                meta_map.insert(EDITOR_CONTEXT_META.into(), editor);
            }
            if !prefix_injections.is_empty()
                && let Ok(encoded) = serde_json::to_value(prefix_injections)
            {
                meta_map.insert(AGENT_MESSAGE_CONTEXT_INJECTIONS_META.into(), encoded);
            }
            if !effective_parts.is_empty()
                && let Ok(encoded_parts) = serde_json::to_value(&effective_parts)
            {
                meta_map.insert("attachment_parts".into(), encoded_parts);
            }
            if !meta_map.is_empty() {
                user_message.metadata = Some(serde_json::Value::Object(meta_map));
            }
            let pre_turn_session_id = session.session_id.clone();
            let pre_turn_seq = session.next_event_sequence;
            let profile_id = session.profile_id.clone();
            let mut active_session_id = pre_turn_session_id.clone();

            let run_outcome = self
                .execute_turn_with_retry(
                    conversation_id,
                    &pre_turn_session_id,
                    pre_turn_seq,
                    &profile_id,
                    &mut active_session_id,
                    &mut turn_id,
                    |sid, tid| {
                        let mut message = user_message.clone();
                        self.engine
                            .prepare_memories(sid, &memories, &mut message.metadata);
                        let sent = sent.clone();
                        sent.unwrap_or_else(|| SentMessage::going_on(tid))
                            .note_in(tid, &mut message.metadata);
                        let mut request = AgentRunRequest::new(profile_id.clone(), vec![message]);
                        request.session_id = Some(sid.to_owned());
                        request.turn_id = Some(tid.to_owned());
                        request.max_steps = self
                            .engine
                            .effective_max_steps_for_profile(&profile_id)
                            .unwrap_or(DEFAULT_CODING_MAX_STEPS);
                        request.permission_mode = permission_mode;
                        request.approval_denial_policy =
                            ApprovalDenialPolicy::ContinueWithToolError;
                        request.stream = true;
                        self.apply_conversation_request_overrides(
                            conversation_id,
                            &profile_id,
                            reasoning_effort,
                            &mut request,
                        );
                        request
                    },
                )
                .and_then(|result| {
                    self.settle_waiting_approvals(
                        conversation_id,
                        &active_session_id,
                        &profile_id,
                        permission_mode,
                        result,
                        Vec::new(),
                    )
                })
                .and_then(|result| {
                    self.end_waiting_if_stopped(
                        conversation_id,
                        &active_session_id,
                        &turn_id,
                        result,
                    )
                });

            match run_outcome {
                Ok(mut result) => {
                    if result.status == AgentRunStatus::Completed {
                        self.maybe_auto_extract_memories(
                            conversation_id,
                            &active_session_id,
                            &effective_prompt,
                            &result,
                        );
                    }
                    self.notify_turn_status_if_needed(&active_session_id, &result.status);
                    if result.status == AgentRunStatus::Completed {
                        let (notices, stop_feedback) = self
                            .fire_turn_end_hooks_with_stop_feedback(
                                &active_session_id,
                                &turn_id,
                                &result.status,
                            )?;
                        for notice in notices {
                            result.messages.push(AgentMessage::system(notice));
                        }
                        if self.is_turn_over(conversation_id) {
                            return Ok(result);
                        }
                        if let Some(feedback) = stop_feedback {
                            if stop_continuations < 3 {
                                self.note_effects(
                                    conversation_id,
                                    Some(&active_session_id),
                                    &turn_id,
                                );
                                stop_continuations += 1;
                                effective_prompt = stop_feedback_prompt(&feedback);
                                effective_parts.clear();
                                sent = None;
                                session = self.ensure_conversation_session(conversation_id)?;
                                let followup_msg = AgentMessage::user(&effective_prompt);
                                let _ = self.maybe_auto_compact_before_turn(
                                    conversation_id,
                                    &mut session,
                                    Some(&followup_msg),
                                )?;
                                turn_id = self.turn_after(conversation_id, &turn_id);
                                continue;
                            }
                            return Err(HarnessError::Agent(feedback));
                        }
                        if let Some(prompt) =
                            self.background_results_prompt(conversation_id, &active_session_id)
                        {
                            self.note_effects(conversation_id, Some(&active_session_id), &turn_id);
                            effective_prompt = prompt;
                            effective_parts.clear();
                            sent = None;
                            session = self.ensure_conversation_session(conversation_id)?;
                            // That can have taken long.
                            memories = self.engine.provided_memories(&session, "", None);
                            let followup_msg = AgentMessage::user(&effective_prompt);
                            let _ = self.maybe_auto_compact_before_turn(
                                conversation_id,
                                &mut session,
                                Some(&followup_msg),
                            )?;
                            turn_id = self.turn_after(conversation_id, &turn_id);
                            continue;
                        }
                    } else {
                        self.apply_terminal_turn_end_hooks(
                            &active_session_id,
                            &turn_id,
                            &mut result,
                        )?;
                    }
                    return Ok(result);
                }
                Err(err @ HarnessError::Cancelled { .. }) => {
                    // An attempt that failed before was taken back with its message.
                    if let Some(sent) = &sent {
                        self.record_unanswered_prompt(
                            conversation_id,
                            &turn_id,
                            &effective_prompt,
                            &effective_parts,
                            editor.as_ref(),
                            sent,
                        );
                    }
                    let _ = self.fire_turn_end_hooks(
                        &active_session_id,
                        &turn_id,
                        &AgentRunStatus::Cancelled,
                    );
                    return Err(err);
                }
                Err(err) => {
                    self.note_effects(conversation_id, Some(&active_session_id), &turn_id);
                    if overflow_compaction_attempts < MAX_OVERFLOW_COMPACTION_ATTEMPTS
                        && is_context_overflow_error(&err)
                        && let Ok(completed_tools) = self
                            .collect_completed_turn_tool_actions(&active_session_id, pre_turn_seq)
                    {
                        let committed_side_effects = self.turn_committed_side_effects(
                            &active_session_id,
                            pre_turn_seq,
                            &turn_id,
                        );
                        if !committed_side_effects {
                            let _ = self.rewind_conversation_session_if_advanced(
                                conversation_id,
                                &pre_turn_session_id,
                                pre_turn_seq,
                                &profile_id,
                            );
                        }
                        let plan = self.budget_plan_for_conversation(conversation_id, &profile_id);
                        let prefer_keep_one =
                            overflow_compaction_attempts == 0 && !committed_side_effects;
                        let tail_budget = if overflow_compaction_attempts == 0 {
                            Some(plan.tail_token_budget)
                        } else {
                            Some((plan.tail_token_budget / 2).max(1_024))
                        };
                        self.engine.push_conversation_status_note(
                            conversation_id,
                            "上下文超出上限，正在自动压缩...",
                        );
                        match self.compact_for_overflow_recovery(
                            conversation_id,
                            &plan,
                            prefer_keep_one,
                            tail_budget,
                        ) {
                            Ok(report) if report.compacted => {
                                overflow_compaction_attempts += 1;
                                session = self.ensure_conversation_session(conversation_id)?;
                                if committed_side_effects {
                                    effective_prompt = format_overflow_continuation_prompt(
                                        "Context was automatically compacted mid-turn to free space.",
                                        &completed_tools,
                                        "without repeating already-finished file edits or commands.",
                                    );
                                    effective_parts.clear();
                                    sent = None;
                                }
                                self.engine.push_conversation_status_note(
                                    conversation_id,
                                    "上下文已自动压缩，正在继续...",
                                );
                                turn_id = self.turn_after(conversation_id, &turn_id);
                                continue;
                            }
                            Err(cancel_err @ HarnessError::Cancelled { .. }) => {
                                if !committed_side_effects && let Some(sent) = &sent {
                                    self.record_unanswered_prompt(
                                        conversation_id,
                                        &turn_id,
                                        &effective_prompt,
                                        &effective_parts,
                                        editor.as_ref(),
                                        sent,
                                    );
                                }
                                return Err(cancel_err);
                            }
                            Err(refusal) if is_cost_refusal(&refusal.to_string()) => {
                                return Err(refusal);
                            }
                            _ => {}
                        }
                    }
                    let is_unknown =
                        self.engine
                            .get_session(&active_session_id)
                            .is_ok_and(|failed| {
                                has_message_of(&failed, &turn_id)
                                    && failed.messages.len() <= session.messages.len()
                            });
                    let is_kept = err.is_provider_failure();
                    if is_unknown && is_kept {
                        // It stays in the conversation, so the next answer has to know it.
                        let asked = vec![user_message];
                        let _ = self.engine.append_session_history(
                            &active_session_id,
                            asked,
                            Vec::new(),
                            false,
                        );
                    }
                    self.fire_notification_hook(
                        &active_session_id,
                        &format!("Agent turn failed: {err}"),
                    );
                    let _ = self.fire_turn_end_hooks(
                        &active_session_id,
                        &turn_id,
                        &AgentRunStatus::Failed,
                    );
                    return Err(if is_unknown && !is_kept && sent.is_some() {
                        HarnessError::MessageRefused(Box::new(err))
                    } else {
                        err
                    });
                }
            }
        }
    }

    fn budget_plan_for_conversation(
        &self,
        conversation_id: &ConversationId,
        profile_id: &str,
    ) -> ContextBudgetPlan {
        let prompt_target =
            self.engine
                .resolve_prompt_target(profile_id, Some(conversation_id), None, None);
        self.engine.context_budget_plan_for_provider(
            prompt_target.provider_id.as_deref(),
            Some(&prompt_target.model_id),
        )
    }

    fn base_prefix_injections_for_conversation(
        &self,
        session: &AgentSession,
        conversation_id: &ConversationId,
    ) -> Vec<AgentMessageContextInjection> {
        let prompt_target = self.engine.resolve_prompt_target(
            &session.profile_id,
            Some(conversation_id),
            None,
            None,
        );
        self.engine.profile_system_injections_for_model(
            &session.profile_id,
            Some(&prompt_target.model_id),
            Some(&prompt_target.protocol_family),
        )
    }

    fn projected_context_tokens_for_session(
        &self,
        session: &AgentSession,
        prompt_target: &ResolvedPromptTarget,
        incoming: Option<&AgentMessage>,
    ) -> u64 {
        let incoming_tokens =
            incoming.map_or(0, |msg| estimate_messages_tokens(std::slice::from_ref(msg)));
        let profile_tools = self.engine.tools_for_profile(&session.profile_id);
        let base_prefix_injections = self.engine.profile_system_injections_for_model(
            &session.profile_id,
            Some(&prompt_target.model_id),
            Some(&prompt_target.protocol_family),
        );
        let profile_instructions: Vec<String> = base_prefix_injections
            .iter()
            .chain(&self.engine.principle_injections(session))
            .map(|inj| inj.text.clone())
            .collect();
        let dynamic_context_reserve = if profile_instructions.is_empty() {
            0
        } else {
            2_048
        };
        let estimated_floor = estimate_messages_tokens(&session.messages)
            .saturating_add(incoming_tokens)
            .saturating_add(estimate_prompt_overhead_tokens(
                &profile_instructions,
                &profile_tools,
            ))
            .saturating_add(dynamic_context_reserve);

        if let Some(anchor) = self.engine.session_context_anchor(&session.session_id)
            && let Some(covered) = anchor.session_message_count
            && covered <= session.messages.len()
        {
            let delta = estimate_messages_tokens(&session.messages[covered..]);
            let anchor_est = anchor
                .input_tokens
                .saturating_add(delta)
                .saturating_add(incoming_tokens);
            return anchor_est.max(estimated_floor);
        }
        estimated_floor
    }

    fn maybe_auto_compact_before_turn(
        &self,
        conversation_id: &ConversationId,
        session: &mut AgentSession,
        incoming: Option<&AgentMessage>,
    ) -> Result<Option<ContextCompactionReport>, HarnessError> {
        let prompt_target = self.engine.resolve_prompt_target(
            &session.profile_id,
            Some(conversation_id),
            None,
            None,
        );
        let plan = self.engine.context_budget_plan_for_provider(
            prompt_target.provider_id.as_deref(),
            Some(&prompt_target.model_id),
        );
        let projected =
            self.projected_context_tokens_for_session(session, &prompt_target, incoming);
        if projected < plan.auto_compact_threshold {
            return Ok(None);
        }
        let options = ContextCompactionOptions {
            keep_recent_turns: 2,
            max_summary_chars: plan.max_summary_chars(),
            use_model_summary: true,
        };
        // Instructions and tools may fill the context. What the conversation can give is worth the
        // price only if it is more than a summary may take.
        let summary_size = plan
            .summary_max_output_tokens()
            .min(plan.effective_input_budget / 20);
        let split = partition_session_for_compaction_with_budget(
            session,
            options.keep_recent_turns,
            Some(plan.tail_token_budget),
            true,
        );
        if split.is_none_or(|split| {
            estimate_messages_tokens(&session.messages)
                <= estimate_messages_tokens(&split.recent_messages).saturating_add(summary_size)
        }) {
            return Ok(None);
        }
        self.engine
            .push_conversation_status_note(conversation_id, "上下文接近上限，正在自动压缩...");
        let report = match self.compact_conversation_session_internal(
            conversation_id,
            options,
            Some(plan.tail_token_budget),
            Some(plan),
            true,
            true,
        ) {
            Ok(report) => Some(report),
            Err(err @ HarnessError::Cancelled { .. }) => return Err(err),
            Err(_) => None,
        };
        // Another session may be bound now, or the old one hold the price of the summary.
        *session = self.ensure_conversation_session(conversation_id)?;
        let Some(report) = report.filter(|report| report.compacted) else {
            return Ok(None);
        };
        self.engine
            .push_conversation_status_note(conversation_id, "上下文已自动压缩，正在继续...");
        Ok(Some(report))
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_turn_with_retry<F>(
        &self,
        conversation_id: &ConversationId,
        pre_turn_session_id: &str,
        pre_turn_seq: u64,
        profile_id: &str,
        active_session_id: &mut String,
        turn_id: &mut String,
        mut build_request: F,
    ) -> Result<AgentRunResult, HarnessError>
    where
        F: FnMut(&str, &str) -> AgentRunRequest,
    {
        let mut attempt = 0usize;
        loop {
            let initial_cancel_gen = self.engine.session_cancel_generation(active_session_id);
            let request = build_request(active_session_id, turn_id);
            let is_stopped = || self.is_turn_over(conversation_id);
            match self.engine.run_turn_unless(request, &is_stopped) {
                Ok(result) => return Ok(result),
                Err(err @ HarnessError::Cancelled { .. }) => return Err(err),
                Err(err) => {
                    self.note_effects(conversation_id, Some(active_session_id), turn_id);
                    if attempt >= MAX_TRANSIENT_TURN_RETRIES || !is_retryable_turn_error(&err) {
                        return Err(err);
                    }
                    // Never auto-replay a turn that already committed side effects (file edits,
                    // terminal/external commands, checkpoints) — fail loudly instead of duplicating them.
                    if self.turn_committed_side_effects(active_session_id, pre_turn_seq, turn_id) {
                        return Err(err);
                    }
                    let backoff = parse_retry_after_duration(&err.to_string())
                        .unwrap_or_else(|| transient_retry_backoff(attempt));
                    let is_wanted =
                        self.sleep_unless_cancelled(active_session_id, initial_cancel_gen, backoff);
                    // Rewind the failed attempt's emitted events/messages to `pre_turn_seq`
                    // so retrying with the same user message never duplicates it in history.
                    if let Ok(rewound) = self.rewind_conversation_session_if_advanced(
                        conversation_id,
                        pre_turn_session_id,
                        pre_turn_seq,
                        profile_id,
                    ) {
                        *active_session_id = rewound.session_id;
                    }
                    if !is_wanted {
                        return Err(HarnessError::Cancelled {
                            reason: "agent turn cancelled during retry backoff".into(),
                            partial_output: None,
                        });
                    }
                    attempt += 1;
                    *turn_id = self.turn_after(conversation_id, turn_id);
                }
            }
        }
    }

    /// Rewinds `conversation_id` back to `(source_session_id, pre_turn_seq)` when a failed turn attempt
    /// already appended events (such as `UserMessage` / `TurnState`) to the active session.
    fn rewind_conversation_session_if_advanced(
        &self,
        conversation_id: &ConversationId,
        source_session_id: &str,
        pre_turn_seq: u64,
        profile_id: &str,
    ) -> Result<AgentSession, HarnessError> {
        let conversation = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let current_binding = bindings.first();
        if let Some(binding) = current_binding
            && let Some(current) = self.engine.find_session(binding.agent_session.as_str())?
            && current.session_id == source_session_id
            && current.next_event_sequence <= pre_turn_seq
        {
            return Ok(current);
        }

        let clean_session = if pre_turn_seq == 0 {
            self.engine
                .create_session(profile_id, Some(conversation.title.clone()))?
        } else {
            let target_session_id = format!("sess-{}", Uuid::new_v4());
            self.engine.fork_session_with_profile(
                source_session_id,
                &target_session_id,
                Some(pre_turn_seq),
                Some(profile_id),
            )?
        };
        let replacement = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            conversation_id: conversation.id,
            agent_session: AgentSessionRef::new(clean_session.session_id.clone())?,
            profile_id: Some(clean_session.profile_id.clone()),
            revision: ProductRevision::INITIAL,
        };
        self.product_store
            .replace_binding_for_conversation(replacement)?;
        Ok(clean_session)
    }

    fn sleep_unless_cancelled(
        &self,
        session_id: &str,
        initial_cancel_gen: u64,
        total: Duration,
    ) -> bool {
        let step = Duration::from_millis(50);
        let mut slept = Duration::ZERO;
        while slept < total {
            if self.engine.session_cancel_generation(session_id) != initial_cancel_gen {
                return false;
            }
            let wait = (total - slept).min(step);
            std::thread::sleep(wait);
            slept += wait;
        }
        self.engine.session_cancel_generation(session_id) == initial_cancel_gen
    }

    fn automatic_decision(
        &self,
        conversation_id: &ConversationId,
        request: &PermissionRequest,
        input: &serde_json::Value,
    ) -> AutomaticDecision {
        let decision = self.engine.permission_modes().automatic_decision(
            Some(conversation_id),
            self.effective_lilia_permission_mode_for_conversation(conversation_id),
            &request.tool,
            &request.side_effect,
            input,
        );
        if decision == AutomaticDecision::Undecided
            && self
                .engine
                .mcp()
                .runs_unasked(&request.session_id, &request.tool)
        {
            return AutomaticDecision::Approved;
        }
        decision
    }

    /// Runs the hooks of every waiting call that was not judged yet. Returns the calls whose input
    /// they changed.
    fn judge_waiting_calls(
        &self,
        conversation_id: &ConversationId,
        session: &AgentSession,
        waiting: &[(PermissionRequest, Option<serde_json::Value>)],
    ) -> Vec<PermissionRequest> {
        let session_id = session.session_id.as_str();
        let mut changed = Vec::new();
        for (request, input) in waiting {
            if self.engine.judged_calls().find(request).is_some() {
                continue;
            }
            let mut call = match input {
                Some(input) => {
                    self.judge_waiting_call(conversation_id, session_id, request, input.clone())
                }
                None => JudgedCall::refused(
                    request.clone(),
                    "its call id is not unique; send the call again",
                ),
            };
            if call.is_changed() {
                changed.push(request.clone());
                // The log otherwise only has the input of the model.
                let shown = call.pending().description();
                let _ = self.record_hook_notices_in_session(
                    session_id,
                    &request.turn_id,
                    PERMISSION_REQUEST_LABEL,
                    vec![format!("`{}` {shown}", request.tool)],
                );
            }
            if call.refusal.is_none() && chose_criteria_only(session, request) {
                call.keep_only_criteria();
            }
            self.engine.judged_calls().add(call);
        }
        changed
    }

    /// Puts the changes of tasks among `calls`, which are those of one answer in its order, into
    /// words. Leaves out what is settled without a person. With `answers`, a call that cannot
    /// succeed is refused instead of asked about, unless one of them is for a card that may already
    /// have said so; that takes the write lock of the store.
    fn describe_task_calls(
        &self,
        conversation_id: &ConversationId,
        calls: &mut [JudgedCall],
        answers: Option<&[ApprovalAnswer]>,
    ) {
        let Some(tools) = self.engine.task_tools() else {
            return;
        };
        // What such a call needs may only exist once the one before it ran.
        let mut follows_another = false;
        for call in calls {
            let request = &call.request;
            if call.refusal.is_some() || !WRITE_TOOLS.contains(&request.tool.as_str()) {
                continue;
            }
            let judge = |input: &_| self.automatic_decision(conversation_id, request, input);
            if let Some((kind, _)) = call.settle(judge) {
                follows_another |= kind == PermissionDecisionKind::Approved
                    && !TaskApproval::is_outdated(tools, request, call.input());
                continue;
            }
            let is_outdated = || TaskApproval::is_outdated(tools, request, call.input());
            if let Some(answers) = answers
                && !follows_another
                && let Err(error) = check_call(tools, request, call.input())
                && error.code != "task.unavailable"
                && !(answers.iter().any(|it| is_answer(&it.decision, request)) && is_outdated())
            {
                call.refusal = Some(format!("the call cannot succeed: {}", error.message));
                continue;
            }
            call.task = TaskApproval::describe(tools, request, call.input());
            call.counts_on_another = follows_another && call.task.is_none();
            follows_another |= !TaskApproval::is_outdated(tools, request, call.input());
        }
    }

    fn store_criteria_only_choice(
        &self,
        request: &PermissionRequest,
        approved: &CriteriaOnly,
    ) -> bool {
        let Ok(session) = self.engine.get_session(&request.session_id) else {
            return false;
        };
        let event = AgentEventEnvelope {
            session_id: request.session_id.clone(),
            sequence: session.next_event_sequence.saturating_add(1),
            meta: AgentEventMeta::new(
                format!("approval:criteria-only:{}", Uuid::new_v4()),
                "lilia.approval",
            )
            .with_turn(request.turn_id.clone()),
            event: AgentEvent::ContextInjected {
                turn_id: request.turn_id.clone(),
                text: format!("只批准了完成条件：{}", approved.shown.to_text()),
                provenance: ContextProvenance::new(
                    CRITERIA_ONLY_SOURCE,
                    APPROVAL_KIND,
                    &request.action_id,
                    request.version.to_string(),
                ),
                placement: ContextInjectionPlacement::Trailing,
            },
        };
        self.engine
            .append_session_history(&request.session_id, Vec::new(), vec![event], false)
            .is_ok()
    }

    fn judge_waiting_call(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
        request: &PermissionRequest,
        input: serde_json::Value,
    ) -> JudgedCall {
        let judge =
            |input: &serde_json::Value| self.automatic_decision(conversation_id, request, input);
        let mut call = JudgedCall::new(request.clone(), input);
        if judge(&call.original) == AutomaticDecision::Denied {
            call.refusal = Some(format!(
                "denied by durable permission rule for `{}`",
                request.tool
            ));
            return call;
        }
        let hooks = match self.engine.hook_engine(session_id) {
            Ok(hooks) => hooks,
            Err(err) => {
                call.refusal = Some(format!("failed loading hooks: {err}"));
                return call;
            }
        };

        match hooks.run_permission_request(
            Some(session_id),
            Some(&request.turn_id),
            &request.tool,
            call.original.clone(),
        ) {
            Ok(outcome) => {
                let notices = normalize_hook_notices(outcome.injected_messages);
                if !notices.is_empty() {
                    let _ = self.record_hook_notices_in_session(
                        session_id,
                        &request.turn_id,
                        PERMISSION_REQUEST_LABEL,
                        notices,
                    );
                }
                if outcome.decision == HookDecisionKind::Deny {
                    call.refusal = Some(outcome.reason.unwrap_or_else(|| {
                        format!("denied by lifecycle hook for `{}`", request.tool)
                    }));
                    return call;
                }
                call.hook_input = outcome
                    .modified_input
                    .filter(|input| *input != call.original);
                call.hook_decision = (outcome.decision_explicit
                    || outcome.decision == HookDecisionKind::Ask)
                    .then_some(outcome.decision);
            }
            Err(err) => {
                let _ = self.record_hook_notices_in_session(
                    session_id,
                    &request.turn_id,
                    PERMISSION_REQUEST_LABEL,
                    vec![err.to_string()],
                );
                call.hook_decision = Some(HookDecisionKind::Ask);
                call.hook_failed = true;
            }
        }

        let settled = call.settle(judge);
        if matches!(settled, Some((PermissionDecisionKind::Rejected, _))) {
            return call;
        }
        let approved_before = settled.is_some();
        let refusal = match hooks.run_pre_tool_use(
            Some(session_id),
            Some(&request.turn_id),
            &request.tool,
            call.input().clone(),
        ) {
            Ok(outcome) if outcome.decision == HookDecisionKind::Deny => {
                Some(append_hook_notices_to_reason(
                    outcome.reason.unwrap_or_else(|| {
                        format!("denied by lifecycle hook for `{}`", request.tool)
                    }),
                    &outcome.injected_messages,
                ))
            }
            Ok(outcome) => {
                call.tool_hook_asks = outcome.decision == HookDecisionKind::Ask;
                call.tool_hook_input = outcome.modified_input.filter(|input| input != call.input());
                call.notices = outcome.injected_messages;
                // A run nobody watches goes on without a call that only its hooks hold up.
                (approved_before
                    && call.settle(judge).is_none()
                    && self.engine.subagent_manager().is_unattended(session_id))
                .then(|| {
                    append_hook_notices_to_reason(
                        outcome.reason.unwrap_or_else(|| {
                            format!("lifecycle hook requires approval for `{}`", request.tool)
                        }),
                        &call.notices,
                    )
                })
            }
            Err(err) => Some(format!("pre_tool_use hook failed: {err}")),
        };
        call.refusal = refusal;
        call
    }

    /// Records `answers` and runs the waiting calls once each of them is settled by a rule, a hook
    /// or a person; what is settled is kept until then. A result that still waits lists only the
    /// calls that need a person.
    fn settle_waiting_approvals(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
        profile_id: &str,
        permission_mode: AgentPermissionMode,
        mut result: AgentRunResult,
        mut answers: Vec<ApprovalAnswer>,
    ) -> Result<AgentRunResult, HarnessError> {
        if permission_mode == AgentPermissionMode::ReadOnly {
            return Ok(result);
        }
        while result.status == AgentRunStatus::WaitingApproval {
            let session = self.engine.get_session(session_id)?;
            let waiting = waiting_calls(&session);
            if waiting.is_empty() {
                break;
            }
            let changed = self.judge_waiting_calls(conversation_id, &session, &waiting);
            // Nobody has seen these inputs yet.
            answers.retain(|answer| {
                answer.decision.decision != PermissionDecisionKind::Approved
                    || !changed
                        .iter()
                        .any(|request| is_answer(&answer.decision, request))
            });
            let requests: Vec<PermissionRequest> =
                waiting.into_iter().map(|(request, _)| request).collect();
            let judged = self.engine.judged_calls();
            let mut calls: Vec<JudgedCall> = requests
                .iter()
                .filter_map(|request| judged.find(request))
                .collect();
            self.describe_task_calls(conversation_id, &mut calls, Some(&answers));
            for call in calls {
                judged.update(call);
            }
            let is_answered = !answers.is_empty();
            let settled = self.engine.judged_calls().settle(
                &requests,
                &std::mem::take(&mut answers),
                |request, input| self.automatic_decision(conversation_id, request, input),
                |request, approved| self.store_criteria_only_choice(request, approved),
                |request, input| {
                    let tools = self.engine.task_tools();
                    tools.is_some_and(|tools| TaskApproval::is_outdated(tools, request, input))
                },
            );
            if settled.iter().any(Option::is_none) {
                if is_answered {
                    // Another call may have counted on the one that was refused just now.
                    continue;
                }
                result.pending_approvals = requests
                    .into_iter()
                    .zip(settled)
                    .filter_map(|(request, settled)| settled.is_none().then_some(request))
                    .collect();
                break;
            }
            let mut decisions = Vec::with_capacity(requests.len());
            let mut denials = HashMap::new();
            for (request, (kind, denial)) in requests.iter().zip(settled.into_iter().flatten()) {
                decisions.push(decision_for(request, kind));
                if let Some(denial) = denial {
                    denials.insert(request.action_id.clone(), denial);
                }
            }
            result = self.engine.resolve_approval_with_denials(
                session_id,
                profile_id,
                &requests[0].turn_id,
                decisions,
                permission_mode,
                self.conversation_model_override(conversation_id).as_deref(),
                self.conversation_reasoning_effort(conversation_id),
                denials,
                &|| self.is_turn_over(conversation_id),
            )?;
            if result.pending_approvals == requests {
                break;
            }
        }
        Ok(result)
    }

    /// Adds the input that would run to each waiting call of `view` and leaves out the calls that
    /// are already settled.
    fn show_waiting_calls(
        &self,
        conversation_id: &ConversationId,
        view: &mut LiliaTrajectoryView,
    ) -> Result<(), HarnessError> {
        if view.pending_approvals.is_empty() {
            return Ok(());
        }
        let session = self.engine.get_session(&view.session_id)?;
        let waiting = waiting_calls(&session);
        let mut open = Vec::new();
        let mut calls = Vec::new();
        for pending in &view.pending_approvals {
            let request = &pending.request;
            if let Some(call) = self.engine.judged_calls().find(request) {
                let settled =
                    call.settle(|input| self.automatic_decision(conversation_id, request, input));
                open.push(settled.is_none());
                calls.push(call);
                continue;
            }
            open.push(
                self.engine.run_states().state(conversation_id) != ConversationRunState::Running,
            );
            let input = waiting
                .iter()
                .find(|(known, _)| known == request)
                .and_then(|(_, input)| input.clone());
            let Some(input) = input else {
                continue;
            };
            let mut call = JudgedCall::new(request.clone(), input);
            if chose_criteria_only(&session, request) {
                call.keep_only_criteria();
            }
            calls.push(call);
        }
        self.describe_task_calls(conversation_id, &mut calls, None);
        for call in calls {
            if let Some(pending) = view
                .pending_approvals
                .iter_mut()
                .find(|pending| pending.request == call.request)
            {
                *pending = call.pending();
            }
        }
        let is_running =
            self.engine.run_states().state(conversation_id) == ConversationRunState::Running;
        // Settled calls that still wait, for example because the mode changed, need a push.
        if is_running || open.contains(&true) {
            let mut open = open.into_iter();
            view.pending_approvals
                .retain(|_| open.next().unwrap_or(true));
        }
        Ok(())
    }

    /// Has the run at work know it if a turn may have changed something, before anything takes back
    /// what the log says about that.
    fn note_effects(&self, conversation_id: &ConversationId, session: Option<&str>, turn_id: &str) {
        let turns = self.engine.conversation_turns();
        if turns.has_effect(conversation_id) {
            return;
        }
        let session = session.map(str::to_owned);
        let session = session.or_else(|| self.bound_session(conversation_id).ok()?);
        if session.is_none_or(|session| {
            self.engine.hook_effects().take(&session) || !self.surely_did_nothing(&session, turn_id)
        }) {
            turns.note_effect(conversation_id);
        }
    }

    /// Stricter than [`Self::turn_committed_side_effects`]: a call that did not end or failed can
    /// have changed something, and so can a tool nobody knows.
    fn surely_did_nothing(&self, session_id: &str, turn_id: &str) -> bool {
        let checkpoints = self.engine.checkpoint_store();
        let commands = checkpoints.commands_of_turn(session_id, turn_id);
        let changes = self.engine.list_session_checkpoints(session_id);
        let Ok(session) = self.engine.get_session(session_id) else {
            return false;
        };
        commands.is_ok_and(|commands| commands.is_empty())
            && checkpoints.can_read_turn(session_id, turn_id)
            && changes.is_ok_and(|all| all.iter().all(|one| one.turn_id != turn_id))
            && session.events.iter().all(|event| match &event.event {
                AgentEvent::ToolCallStarted {
                    turn_id: turn,
                    name,
                    ..
                } => turn != turn_id || ONLY_READS.contains(&name.as_str()),
                _ => true,
            })
    }

    fn turn_committed_side_effects(
        &self,
        session_id: &str,
        pre_turn_seq: u64,
        turn_id: &str,
    ) -> bool {
        if let Ok(checkpoints) = self.engine.list_session_checkpoints(session_id)
            && checkpoints.iter().any(|cp| cp.turn_id == turn_id)
        {
            return true;
        }
        let Ok(session) = self.engine.get_session(session_id) else {
            return true;
        };
        let descriptors = self
            .engine
            .tool_registry()
            .list(AgentToolListRequest { profile_id: None })
            .tools;
        let mut completed_ids = std::collections::BTreeSet::new();
        for env in &session.events {
            if env.sequence <= pre_turn_seq {
                continue;
            }
            if let AgentEvent::ToolCallCompleted { call_id, .. }
            | AgentEvent::ToolResult { call_id, .. } = &env.event
            {
                completed_ids.insert(call_id.as_str());
            }
        }
        let failed_msg_call_ids: std::collections::BTreeSet<String> = session
            .messages
            .iter()
            .filter(|msg| msg.role == AgentRole::Tool)
            .filter_map(|msg| {
                let meta = msg.metadata.as_ref()?;
                let is_err =
                    meta.get("is_error").and_then(serde_json::Value::as_bool) == Some(true);
                if !is_err {
                    return None;
                }
                meta.get("call_id")
                    .or_else(|| meta.get("tool_call_id"))
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .collect();

        for env in &session.events {
            if env.sequence <= pre_turn_seq {
                continue;
            }
            if let AgentEvent::ToolCallStarted { call_id, name, .. } = &env.event
                && completed_ids.contains(call_id.as_str())
                && !failed_msg_call_ids.contains(call_id.as_str())
            {
                let mutating_descriptor = descriptors.iter().any(|desc| {
                    desc.name == *name
                        && matches!(
                            desc.side_effect,
                            ToolSideEffect::WorkspaceWrite | ToolSideEffect::ExternalWrite
                        )
                });
                let mutating_name = matches!(
                    name.as_str(),
                    "workspace.write_file"
                        | "workspace.edit_file"
                        | "workspace.delete_file"
                        | "coding.apply_patch"
                        | "coding.git_commit"
                        | "terminal.exec"
                        | "terminal.start"
                        | "terminal.write"
                        | "memory.save"
                        | "subagent.spawn"
                ) || name.starts_with("mcp.");
                if mutating_descriptor || mutating_name {
                    return true;
                }
            }
        }
        false
    }

    fn collect_completed_turn_tool_actions(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> Result<Vec<String>, HarnessError> {
        let session = self.engine.get_session(session_id)?;
        let completed_ids: std::collections::BTreeSet<&str> = session
            .events
            .iter()
            .filter(|env| env.sequence > after_seq)
            .filter_map(|env| match &env.event {
                AgentEvent::ToolCallCompleted { call_id, .. }
                | AgentEvent::ToolResult { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .collect();
        let mut seen_calls = std::collections::BTreeSet::new();
        let mut actions = Vec::new();
        for env in &session.events {
            if env.sequence <= after_seq {
                continue;
            }
            if let AgentEvent::ToolCallStarted { call_id, name, .. } = &env.event
                && completed_ids.contains(call_id.as_str())
                && seen_calls.insert(call_id.as_str())
            {
                actions.push(name.clone());
                if actions.len() >= 8 {
                    break;
                }
            }
        }
        Ok(actions)
    }

    fn compact_for_overflow_recovery(
        &self,
        conversation_id: &ConversationId,
        plan: &ContextBudgetPlan,
        prefer_keep_one_turn: bool,
        tail_budget: Option<u64>,
    ) -> Result<ContextCompactionReport, HarnessError> {
        let max_summary_chars = plan.max_summary_chars();
        if prefer_keep_one_turn {
            let report = self.compact_conversation_session_internal(
                conversation_id,
                ContextCompactionOptions {
                    keep_recent_turns: 1,
                    max_summary_chars,
                    use_model_summary: true,
                },
                tail_budget,
                Some(*plan),
                true,
                false,
            )?;
            if report.compacted {
                return Ok(report);
            }
        }
        self.compact_conversation_session_internal(
            conversation_id,
            ContextCompactionOptions {
                keep_recent_turns: 0,
                max_summary_chars,
                use_model_summary: true,
            },
            None,
            Some(*plan),
            true,
            false,
        )
    }

    fn prepare_slash_skill_prompt(
        &self,
        session_id: &str,
        workspace: Option<&Path>,
        prompt: &str,
    ) -> String {
        if prompt.trim_start().starts_with('/')
            && let Ok(report) = self.engine.discover_skills(workspace)
            && let Some(invocation) = report.registry.resolve_slash_command(prompt)
        {
            self.engine
                .set_session_active_skills(session_id, vec![invocation.skill.name.clone()]);
            return invocation.expanded_prompt;
        }
        self.engine
            .set_session_active_skills(session_id, Vec::new());
        prompt.to_owned()
    }

    pub fn run_prepared_turn(
        &self,
        prepared: PreparedConversationTurn,
    ) -> Result<AgentRunResult, HarnessError> {
        let conversation_id = &prepared.conversation_id;
        let place = prepared
            .place
            .unwrap_or_else(|| self.enter(conversation_id, &new_turn_id()));
        self.end_mode_of_run(conversation_id)?;
        let turn_id = place.turn.id();
        let sent = prepared.sent.unwrap_or_else(|| SentMessage::new(&turn_id));
        self.run_message_as_turn(
            conversation_id,
            &prepared.prompt,
            prepared.parts,
            prepared.editor,
            turn_id,
            sent,
        )
    }

    pub fn rename_project(
        &self,
        project_id: &ProjectId,
        new_name: &str,
    ) -> Result<Project, HarnessError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(HarnessError::Agent("project name must not be empty".into()));
        }
        let mut project = self.product_store.get_project(project_id)?;
        project.name = trimmed.to_owned();
        Ok(self.product_store.update_project(project)?)
    }

    pub fn delete_project(&self, project_id: &ProjectId) -> Result<(), HarnessError> {
        Ok(self.product_store.delete_project(project_id)?)
    }

    pub fn rename_conversation(
        &self,
        conversation_id: &ConversationId,
        new_title: &str,
    ) -> Result<ProductConversation, HarnessError> {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return Err(HarnessError::Agent("task title must not be empty".into()));
        }
        Ok(self
            .product_store
            .rename_conversation(conversation_id, trimmed)?)
    }

    /// Chooses where the agent of a conversation works. Refused once the first message was sent,
    /// because the agent has then already seen the files of the old place.
    ///
    /// A prompt that [`Self::run_conversation_prompt_with_parts`] is still preparing does not count as
    /// sent, so its skills and hooks may already have used the old place.
    pub fn set_conversation_workspace(
        &self,
        id: &ConversationId,
        workspace: ConversationWorkspace,
        expected: ExpectedRevision,
    ) -> Result<ProductConversation, HarnessError> {
        self.require_mutable_conversation(id)?;
        let refused = || HarnessError::Agent("对话已经开始，不能再更改工作目录。".into());
        if !self
            .product_store
            .list_legacy_messages_for_conversation(id)?
            .is_empty()
        {
            return Err(refused());
        }
        // Read rather than taken from the run states, which know nothing of an unreadable session.
        for binding in self.product_store.list_bindings_for_conversation(id)? {
            let session = self.engine.get_session(binding.agent_session.as_str())?;
            if ConversationRunState::from_session(&session).is_some() {
                return Err(refused());
            }
        }
        self.engine
            .run_states()
            .while_unused(id, || {
                self.product_store
                    .set_conversation_workspace(id, workspace, expected)
            })
            .ok_or_else(refused)?
            .map_err(HarnessError::from)
    }

    pub fn delete_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<(), HarnessError> {
        self.engine.conversation_stops().stop(conversation_id);
        if let Ok(bindings) = self
            .product_store
            .list_bindings_for_conversation(conversation_id)
        {
            for binding in bindings {
                let session_id = binding.agent_session.as_str();
                let _ = self.engine.interrupt_session(session_id);
                self.engine.forget_settled_turns(session_id);
            }
        }
        self.engine
            .agent_processes()
            .stop_session(conversation_id.as_str());
        let _ = self.engine.todos().replace(conversation_id, Vec::new());
        let _ = self
            .engine
            .plan_modes()
            .remove_conversation(conversation_id);
        let _ = self
            .engine
            .permission_modes()
            .remove_conversation(conversation_id);
        self.product_store.delete_conversation(conversation_id)?;
        let _ = self
            .engine
            .checkpoint_store()
            .discard_undos(conversation_id.as_str());
        self.engine.run_states().forget(conversation_id);
        let turns = self.engine.conversation_turns();
        let stops = self.engine.conversation_stops();
        let subagents = self.engine.subagent_manager();
        stops.forget_deleted(conversation_id, |id| {
            turns.is_free(id) && !subagents.has_active(id)
        });
        Ok(())
    }

    pub fn auto_title_conversation_if_default(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
    ) -> Result<Option<ProductConversation>, HarnessError> {
        let conversation = self.product_store.get_conversation(conversation_id)?;
        if !is_default_conversation_title(&conversation.title) {
            return Ok(None);
        }
        let Some(candidate) = summarize_prompt_title(prompt) else {
            return Ok(None);
        };
        if candidate == conversation.title {
            return Ok(None);
        }
        self.rename_conversation(conversation_id, &candidate)
            .map(Some)
    }

    pub fn interrupt_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<bool, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let state = self.engine.run_states().state(conversation_id);
        self.engine.conversation_stops().stop(conversation_id);
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(false);
        };
        let interrupted = self
            .engine
            .interrupt_session(binding.agent_session.as_str())?;
        // It may still prepare its turn.
        Ok(interrupted || state == ConversationRunState::Running)
    }

    /// Phase 1 of streaming regenerate: forks/creates the target session truncated before
    /// `user_turn_index` (or the last user turn when `None`) and rebinds `conversation_id` to it.
    ///
    /// Callers can subscribe to `prepared.session_id` before running `run_prepared_turn(prepared)`
    /// so live streaming events are received without loss.
    pub fn prepare_regenerate_session(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: Option<usize>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.prepare_regenerate_if(conversation_id, user_turn_index, || Ok(()))
    }

    /// `may_drop` is asked once no other run can add to what is dropped.
    pub(crate) fn prepare_regenerate_if(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: Option<usize>,
        may_drop: impl FnOnce() -> Result<(), HarnessError>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        let place = self.enter_to_drop(conversation_id, may_drop)?;
        let _ = self.require_mutable_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!(
                "task `{conversation_id}` has no bound agent session"
            ))
        })?;
        let session = self.engine.get_session(binding.agent_session.as_str())?;
        let user_messages: Vec<_> = session
            .events
            .iter()
            .filter_map(|env| match &env.event {
                AgentEvent::UserMessage {
                    turn_id,
                    content,
                    metadata,
                } => Some((turn_id, content, metadata.as_ref())),
                _ => None,
            })
            .collect();
        if user_messages.is_empty() {
            return Err(HarnessError::Agent(
                "no user message found to regenerate from".into(),
            ));
        }
        let target_idx = match user_turn_index {
            Some(idx) if idx < user_messages.len() => idx,
            Some(idx) => {
                return Err(HarnessError::Agent(format!(
                    "user turn index {idx} out of bounds ({} user turns)",
                    user_messages.len()
                )));
            }
            None => user_messages.len() - 1,
        };
        let (turn_id, prompt, metadata) = user_messages[target_idx];
        let original_parts = session
            .messages
            .iter()
            .filter(|msg| msg.role == AgentRole::User)
            .nth(target_idx)
            .map(|msg| msg.parts.clone())
            .unwrap_or_default();
        let mut prepared =
            self.rewind_before(place, conversation_id, target_idx, prompt, original_parts)?;
        prepared.editor = EditorContext::from_metadata(metadata);
        // The same message, not another one in its place.
        let again = SentMessage::of(turn_id, metadata);
        prepared.sent = prepared.sent.map(|sent| again.with_history_of(sent));
        Ok(prepared)
    }

    /// Phase 1 of streaming edit-and-resend: forks/creates the target session truncated before
    /// `user_turn_index` and rebinds `conversation_id` to it.
    pub fn prepare_edit_session(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.prepare_edit_session_with_parts(
            conversation_id,
            user_turn_index,
            new_prompt,
            Vec::new(),
        )
    }

    pub fn prepare_edit_session_with_parts(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.prepare_edit_if(conversation_id, user_turn_index, new_prompt, parts, || {
            Ok(())
        })
    }

    /// `may_drop` is asked once no other run can add to what is dropped.
    pub(crate) fn prepare_edit_if(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
        may_drop: impl FnOnce() -> Result<(), HarnessError>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        let place = self.enter_to_drop(conversation_id, may_drop)?;
        self.rewind_before(place, conversation_id, user_turn_index, new_prompt, parts)
    }

    fn enter_to_drop(
        &self,
        conversation_id: &ConversationId,
        may_drop: impl FnOnce() -> Result<(), HarnessError>,
    ) -> Result<RunPlace, HarnessError> {
        let place = self.enter(conversation_id, &new_turn_id());
        self.unless_stopped(conversation_id)?;
        may_drop()?;
        Ok(place)
    }

    fn rewind_before(
        &self,
        place: RunPlace,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        let trimmed = new_prompt.trim();
        if trimmed.is_empty() && parts.is_empty() {
            return Err(HarnessError::Agent("task prompt must not be empty".into()));
        }
        let conversation = self.require_mutable_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!(
                "task `{conversation_id}` has no bound agent session"
            ))
        })?;
        let source = self.engine.get_session(binding.agent_session.as_str())?;
        let target_profile_id = self.effective_profile_id_for_conversation(conversation_id);

        let user_turns: Vec<_> = source
            .events
            .iter()
            .filter_map(|env| match &env.event {
                AgentEvent::UserMessage {
                    turn_id, metadata, ..
                } => Some((
                    turn_id.as_str(),
                    metadata.as_ref(),
                    env.meta.timestamp_unix_ms,
                )),
                _ => None,
            })
            .collect();
        if user_turn_index >= user_turns.len() {
            return Err(HarnessError::Agent(format!(
                "user turn index {user_turn_index} out of bounds ({} user turns)",
                user_turns.len()
            )));
        }
        let (target_turn_id, metadata, sent_at) = user_turns[user_turn_index];
        let sent =
            SentMessage::in_place_of(place.turn.id(), &source, target_turn_id, metadata, sent_at);
        let cut_seq = if user_turn_index == 0 {
            None
        } else {
            source
                .events
                .iter()
                .take_while(|env| {
                    env.meta.turn_id.as_deref() != Some(target_turn_id)
                        && match &env.event {
                            AgentEvent::UserMessage { turn_id, .. }
                            | AgentEvent::TurnState { turn_id, .. } => {
                                turn_id.as_str() != target_turn_id
                            }
                            _ => true,
                        }
                })
                .last()
                .map(|env| env.sequence)
        };

        let replacement_session = match cut_seq {
            Some(seq) => {
                let target_session_id = format!("sess-{}", Uuid::new_v4());
                self.engine.fork_session_with_profile(
                    &source.session_id,
                    &target_session_id,
                    Some(seq),
                    Some(&target_profile_id),
                )?
            }
            None => self
                .engine
                .create_session(&target_profile_id, Some(conversation.title.clone()))?,
        };

        let state = ConversationRunState::from_session(&replacement_session);
        let replacement = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            conversation_id: conversation.id.clone(),
            agent_session: AgentSessionRef::new(replacement_session.session_id.clone())?,
            profile_id: Some(replacement_session.profile_id),
            revision: ProductRevision::INITIAL,
        };
        self.product_store
            .replace_binding_for_conversation(replacement)?;
        let baseline = replacement_session.events.last().map_or(0, |e| e.sequence);
        self.engine.record_conversation_session_binding(
            &conversation.id,
            &replacement_session.session_id,
            baseline,
        );
        self.clear_interruption(&conversation.id);
        self.note_dropped_turns(&conversation.id, &turns_after(&source, cut_seq));
        let _ = self
            .product_store
            .touch_conversation(&conversation.id, now_unix_ms());
        self.engine.run_states().settle(&conversation.id, state);

        Ok(PreparedConversationTurn {
            conversation_id: conversation.id,
            session_id: replacement_session.session_id,
            prompt: trimmed.to_owned(),
            parts,
            editor: None,
            user_turn_index,
            sent: Some(sent),
            place: Some(place),
        })
    }

    /// Taking an undo back does not bring these messages back; it only tells about that.
    fn note_dropped_turns(&self, conversation_id: &ConversationId, turns: &HashSet<&str>) {
        let checkpoints = self.engine.checkpoint_store();
        let _ = checkpoints.mark_undos_rewound(conversation_id.as_str(), turns);
    }

    pub fn regenerate_last_reply(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<AgentRunResult, HarnessError> {
        let prepared = self.prepare_regenerate_session(conversation_id, None)?;
        self.run_prepared_turn(prepared)
    }

    pub fn regenerate_from_user_turn(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
    ) -> Result<AgentRunResult, HarnessError> {
        let prepared = self.prepare_regenerate_session(conversation_id, Some(user_turn_index))?;
        self.run_prepared_turn(prepared)
    }

    pub fn edit_and_resend_user_message(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        let prepared = self.prepare_edit_session(conversation_id, user_turn_index, new_prompt)?;
        self.run_prepared_turn(prepared)
    }

    pub fn edit_and_resend_user_message_with_parts(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<AgentRunResult, HarnessError> {
        let prepared = self.prepare_edit_session_with_parts(
            conversation_id,
            user_turn_index,
            new_prompt,
            parts,
        )?;
        self.run_prepared_turn(prepared)
    }

    /// Creates a new [`ProductConversation`] in `product.db` bound to a forked Mutsuki session.
    ///
    /// When `at_user_turn_index` is `Some(idx)`, forks through (inclusive of) user turn `idx`.
    /// When `None`, forks the full conversation history.
    pub fn fork_conversation(
        &self,
        conversation_id: &ConversationId,
        at_user_turn_index: Option<usize>,
    ) -> Result<ProductConversation, HarnessError> {
        let source_conversation = self.product_store.get_conversation(conversation_id)?;
        let workspace = forked_workspace(source_conversation.workspace.clone())?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let source_plan_mode = self.is_conversation_plan_mode(conversation_id);
        let fork_title = format!("{} (Fork)", source_conversation.title);

        let forked_session = if let Some(binding) = bindings.first() {
            let source = self.engine.get_session(binding.agent_session.as_str())?;
            let cut_seq = match at_user_turn_index {
                None => None,
                Some(idx) => {
                    let user_turns: Vec<&str> = source
                        .events
                        .iter()
                        .filter_map(|env| match &env.event {
                            AgentEvent::UserMessage { turn_id, .. } => Some(turn_id.as_str()),
                            _ => None,
                        })
                        .collect();
                    if idx >= user_turns.len() {
                        return Err(HarnessError::Agent(format!(
                            "user turn index {idx} out of bounds ({} user turns)",
                            user_turns.len()
                        )));
                    }
                    let target_turn_id = user_turns[idx];
                    let seq = source
                        .events
                        .iter()
                        .filter(|env| {
                            env.meta.turn_id.as_deref() == Some(target_turn_id)
                                || match &env.event {
                                    AgentEvent::UserMessage { turn_id, .. }
                                    | AgentEvent::TurnState { turn_id, .. }
                                    | AgentEvent::FinalResponse { turn_id, .. } => {
                                        turn_id.as_str() == target_turn_id
                                    }
                                    _ => false,
                                }
                        })
                        .map(|env| env.sequence)
                        .max()
                        .ok_or_else(|| {
                            HarnessError::Agent(format!(
                                "unable to locate turn `{target_turn_id}` boundary for fork"
                            ))
                        })?;
                    Some(seq)
                }
            };
            let target_session_id = format!("sess-fork-{}", Uuid::new_v4());
            let target_profile_id = self.effective_profile_id_for_conversation(conversation_id);
            Some(self.engine.fork_session_with_profile(
                &source.session_id,
                &target_session_id,
                cut_seq,
                Some(&target_profile_id),
            )?)
        } else {
            if let Some(idx) = at_user_turn_index {
                return Err(HarnessError::Agent(format!(
                    "user turn index {idx} out of bounds (task `{conversation_id}` has no bound session)"
                )));
            }
            None
        };

        let new_conversation = create_conversation_in(
            self.product_store,
            Some(&source_conversation.project_id),
            &fork_title,
            Some((source_conversation.id, workspace)),
        )?;
        if let Some(session) = &forked_session {
            self.engine
                .checkpoint_store()
                .assign_session(&session.session_id, new_conversation.id.as_str())?;
        }
        if source_plan_mode {
            let _ = self
                .engine
                .plan_modes()
                .set_enabled(&new_conversation.id, true);
        }
        let modes = self.engine.permission_modes();
        let own = modes.own_lilia_mode(conversation_id);
        if let Err(error) = modes.pin_mode(&new_conversation.id, own) {
            let _ = self.delete_conversation(&new_conversation.id);
            return Err(error);
        }
        if let Some(provider_override) = self.conversation_provider_override(conversation_id) {
            let _ = self
                .set_conversation_provider_override(&new_conversation.id, Some(&provider_override));
        }
        if let Some(model_override) = self.conversation_model_override(conversation_id) {
            let _ =
                self.set_conversation_model_override(&new_conversation.id, Some(&model_override));
        }
        let reasoning_effort = self.conversation_reasoning_effort(conversation_id);
        let _ = self.set_conversation_reasoning_effort(&new_conversation.id, reasoning_effort);
        if let Some(mode) = self.conversation_mode_override(conversation_id) {
            let _ = self.set_conversation_mode_override(&new_conversation.id, Some(mode));
        }
        let overrides = self.engine.conversation_overrides();
        if let Some(profile) = overrides.profile_override(conversation_id.as_str()) {
            let _ = overrides.set_profile_override(new_conversation.id.as_str(), Some(&profile));
        }
        if let Some(temp) = self.conversation_temperature_override(conversation_id) {
            let _ = self.set_conversation_temperature_override(&new_conversation.id, Some(temp));
        }
        if let Some(max_tok) = self.conversation_max_output_tokens_override(conversation_id) {
            let _ = self
                .set_conversation_max_output_tokens_override(&new_conversation.id, Some(max_tok));
        }
        if let Some(budget) = self.conversation_thinking_budget_override(conversation_id) {
            let _ =
                self.set_conversation_thinking_budget_override(&new_conversation.id, Some(budget));
        }
        if let Some(mut session) = forked_session {
            // The turn goes on in the source only.
            let open_turns = open_and_waiting_turns(&session);
            if !open_turns.is_empty() {
                let _ = self.engine.close_turns(
                    &session.session_id,
                    &open_turns,
                    "Not finished in this fork of the conversation.",
                );
                session = self.engine.get_session(&session.session_id)?;
            }
            let state = ConversationRunState::from_session(&session);
            let binding = AgentSessionBinding {
                binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
                conversation_id: new_conversation.id.clone(),
                agent_session: AgentSessionRef::new(session.session_id)?,
                profile_id: Some(session.profile_id),
                revision: ProductRevision::INITIAL,
            };
            self.product_store.record_binding(binding)?;
            self.engine.run_states().settle(&new_conversation.id, state);
        }
        Ok(new_conversation)
    }

    /// Compacts earlier turns of `conversation_id`'s session into a concise summary message inside a new
    /// forked session while preserving recent turns and leaving the original session intact in
    /// durable storage.
    pub fn compact_conversation_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ContextCompactionReport, HarnessError> {
        self.compact_conversation_session_with_options(
            conversation_id,
            ContextCompactionOptions::default(),
        )
    }

    pub fn compact_conversation_session_with_options(
        &self,
        conversation_id: &ConversationId,
        options: ContextCompactionOptions,
    ) -> Result<ContextCompactionReport, HarnessError> {
        self.compact_conversation_session_with_force(conversation_id, options, false)
    }

    pub fn compact_conversation_session_with_force(
        &self,
        conversation_id: &ConversationId,
        options: ContextCompactionOptions,
        force_intra_turn: bool,
    ) -> Result<ContextCompactionReport, HarnessError> {
        // It replaces the session, to which a run still writes.
        let turns = self.engine.conversation_turns();
        let _turn = turns.enter(conversation_id, &new_turn_id());
        self.unless_stopped(conversation_id)?;
        // The request belongs to the session that would be replaced.
        if self.is_waiting(conversation_id) {
            return Err(HarnessError::AnswerBeforeCompacting);
        }
        self.compact_conversation_session_internal(
            conversation_id,
            options,
            None,
            None,
            force_intra_turn,
            false,
        )
    }

    /// With `must_shrink`, the conversation keeps its session if the new one were no smaller.
    #[allow(clippy::too_many_arguments)]
    fn compact_conversation_session_internal(
        &self,
        conversation_id: &ConversationId,
        options: ContextCompactionOptions,
        tail_token_budget: Option<u64>,
        budget_plan: Option<ContextBudgetPlan>,
        force_intra_turn: bool,
        must_shrink: bool,
    ) -> Result<ContextCompactionReport, HarnessError> {
        let conversation = self.require_mutable_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!(
                "task `{conversation_id}` has no bound agent session"
            ))
        })?;
        let source = self.engine.get_session(binding.agent_session.as_str())?;
        let original_message_count = source.messages.len();
        let original_estimated_tokens = estimate_messages_tokens(&source.messages);

        let compact_hooks = self.engine.hook_engine(&source.session_id)?;
        let pre_compact = compact_hooks.run_pre_compact(
            Some(&source.session_id),
            serde_json::json!({
                "task_id": conversation_id.as_str(),
                "force": force_intra_turn,
                "original_messages": original_message_count,
                "original_estimated_tokens": original_estimated_tokens,
            }),
        )?;
        let mut options = options;
        let compact_notices = normalize_hook_notices(pre_compact.injected_messages);
        if matches!(
            pre_compact.decision,
            HookDecisionKind::Deny | HookDecisionKind::Ask
        ) {
            let fallback = if pre_compact.decision == HookDecisionKind::Deny {
                "pre_compact denied by lifecycle hook"
            } else {
                "pre_compact hook requires approval"
            };
            return Err(HarnessError::Agent(format_hook_denial_reason(
                pre_compact.reason,
                &compact_notices,
                fallback,
            )));
        }
        if !compact_notices.is_empty() {
            let _ = self.record_hook_notices_in_session(
                &source.session_id,
                "pre-compact",
                "PreCompact",
                compact_notices,
            );
        }
        if let Some(modified) = pre_compact.modified_input {
            if let Some(keep) = modified.get("keep_recent_turns").and_then(|v| v.as_u64()) {
                options.keep_recent_turns = keep as usize;
            }
            if let Some(max_chars) = modified.get("max_summary_chars").and_then(|v| v.as_u64()) {
                options.max_summary_chars = (max_chars as usize).max(128);
            }
            if let Some(use_model) = modified.get("use_model_summary").and_then(|v| v.as_bool()) {
                options.use_model_summary = use_model;
            }
        }

        let Some(split) = partition_session_for_compaction_with_budget(
            &source,
            options.keep_recent_turns,
            tail_token_budget,
            force_intra_turn,
        ) else {
            let turn_count = source
                .messages
                .iter()
                .filter(|m| m.role == AgentRole::User)
                .count();
            return Ok(ContextCompactionReport {
                conversation_id: conversation.id,
                source_session_id: source.session_id.clone(),
                compacted_session_id: source.session_id,
                compacted: false,
                summarized_turns: 0,
                preserved_turns: turn_count,
                original_message_count,
                compacted_message_count: original_message_count,
                original_estimated_tokens,
                compacted_estimated_tokens: original_estimated_tokens,
                summary: String::new(),
            });
        };

        let target_profile_id = self.effective_profile_id_for_conversation(conversation_id);
        let provider_override = self.conversation_provider_override(conversation_id);
        let model_override = self.conversation_model_override(conversation_id);
        let plan = budget_plan.unwrap_or_else(|| {
            self.budget_plan_for_conversation(conversation_id, &target_profile_id)
        });
        self.seed_conversation_cost(conversation_id);
        let summary_request = format!("compaction-{}", Uuid::new_v4());
        let summarized = if options.use_model_summary && self.engine.has_registered_provider() {
            let prompt = build_model_compaction_prompt_bounded(
                &split.earlier_messages,
                options.max_summary_chars,
                plan.model_compaction_input_chars(),
            );
            match self.engine.summarize_messages_with_target_for_session(
                Some(&source.session_id),
                &target_profile_id,
                &prompt,
                provider_override.as_deref(),
                model_override.as_deref(),
                Some(plan.summary_max_output_tokens()),
                Some(&summary_request),
            ) {
                Ok(text) if !text.trim().is_empty() => Ok(Some(text)),
                Err(err @ HarnessError::Cancelled { .. }) => Err(err),
                // A poorer summary would stay when the limit is raised.
                Err(err) if is_cost_refusal(&err.to_string()) => Err(err),
                _ => Ok(None),
            }
        } else {
            Ok(None)
        };
        let summary_usage = self
            .engine
            .take_usage_of(&source.session_id, &summary_request);
        // The summary was paid for although the new session does not come about.
        let record_usage = || {
            if let Some(usage) = summary_usage.clone() {
                self.engine
                    .record_usage_between_turns(&source.session_id, usage);
            }
        };
        let give_up = |error| {
            record_usage();
            error
        };
        let summary = summarized.map_err(give_up)?.unwrap_or_else(|| {
            build_deterministic_summary(&split.earlier_messages, options.max_summary_chars)
        });

        let mut summarized: Vec<_> = summarized_messages(&source).map(str::to_owned).collect();
        let kept: HashSet<_> = split.recent_events.iter().map(|env| env.sequence).collect();
        let dropped = source
            .events
            .iter()
            .filter(|env| !kept.contains(&env.sequence));
        let messages = dropped.filter_map(sent_message::sent_message);
        summarized.extend(messages.map(|(sent, _)| sent.into_id()));
        let summary_msg = build_compaction_summary_message(
            &source.session_id,
            split.summarized_turns,
            split.preserved_turns,
            original_message_count,
            &summarized,
            &summary,
        );
        let mut compacted_messages = Vec::with_capacity(split.recent_messages.len() + 1);
        compacted_messages.push(summary_msg);
        compacted_messages.extend(split.recent_messages);

        // In the new log, because a turn that goes on in the old one numbers its events itself.
        let kept_events: Vec<_> = summary_usage
            .clone()
            .into_iter()
            .chain(split.recent_events)
            .collect();
        let compacted_events = build_compacted_events(
            "pending",
            &source.session_id,
            split.summarized_turns,
            &summary,
            &kept_events,
        );
        let compacted_estimated_tokens = estimate_messages_tokens(&compacted_messages);
        let compacted_message_count = compacted_messages.len();
        if must_shrink && compacted_estimated_tokens >= original_estimated_tokens {
            record_usage();
            return Ok(ContextCompactionReport {
                conversation_id: conversation.id,
                source_session_id: source.session_id.clone(),
                compacted_session_id: source.session_id,
                compacted: false,
                summarized_turns: 0,
                preserved_turns: split.summarized_turns + split.preserved_turns,
                original_message_count,
                compacted_message_count: original_message_count,
                original_estimated_tokens,
                compacted_estimated_tokens: original_estimated_tokens,
                summary,
            });
        }

        let compacted_session = self
            .engine
            .create_compacted_session(
                &target_profile_id,
                source
                    .title
                    .clone()
                    .or_else(|| Some(conversation.title.clone())),
                compacted_messages,
                compacted_events,
            )
            .map_err(give_up)?;
        let _ = self
            .engine
            .clone_checkpoints_to_session(&source.session_id, &compacted_session.session_id);
        self.engine
            .migrate_active_session_skills(&source.session_id, &compacted_session.session_id);

        let replacement = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            conversation_id: conversation.id.clone(),
            agent_session: AgentSessionRef::new(compacted_session.session_id.clone())?,
            profile_id: Some(compacted_session.profile_id),
            revision: ProductRevision::INITIAL,
        };
        self.product_store
            .replace_binding_for_conversation(replacement)
            .map_err(|error| give_up(error.into()))?;
        let baseline = compacted_session.events.last().map_or(0, |e| e.sequence);
        self.engine.record_conversation_session_binding(
            &conversation.id,
            &compacted_session.session_id,
            baseline,
        );
        self.engine.clear_session_context_anchor(&source.session_id);

        Ok(ContextCompactionReport {
            conversation_id: conversation.id,
            source_session_id: source.session_id,
            compacted_session_id: compacted_session.session_id,
            compacted: true,
            summarized_turns: split.summarized_turns,
            preserved_turns: split.preserved_turns,
            original_message_count,
            compacted_message_count,
            original_estimated_tokens,
            compacted_estimated_tokens,
            summary,
        })
    }

    pub fn submit_conversation_approval(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.submit_conversation_approval_with_reasons(
            conversation_id,
            turn_id,
            decisions,
            HashMap::new(),
        )
    }

    pub fn submit_conversation_approval_with_reasons(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
        mut rejection_reasons: HashMap<String, String>,
    ) -> Result<AgentRunResult, HarnessError> {
        let answers = decisions
            .into_iter()
            .map(|decision| ApprovalAnswer {
                reason: rejection_reasons.remove(&decision.action_id),
                shown: None,
                decision,
            })
            .collect();
        self.answer_conversation_approvals(conversation_id, turn_id, answers)
    }

    /// Records what a person answered. The turn goes on once each of its waiting calls is settled;
    /// an approval of something else than what would run is asked for again.
    pub fn answer_conversation_approvals(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        mut answers: Vec<ApprovalAnswer>,
    ) -> Result<AgentRunResult, HarnessError> {
        let _ = self.require_mutable_conversation(conversation_id)?;
        let _place = self.enter(conversation_id, turn_id);
        self.track_run(conversation_id, Some(turn_id), |servers| {
            servers?;
            self.unless_agent_is_gone(conversation_id, turn_id)?;
            self.seed_conversation_cost(conversation_id);
            let bindings = self
                .product_store
                .list_bindings_for_conversation(conversation_id)?;
            let old_session_id = bindings
                .first()
                .ok_or_else(|| {
                    HarnessError::Agent(format!(
                        "task `{conversation_id}` has no bound agent session"
                    ))
                })?
                .agent_session
                .as_str()
                .to_owned();
            let session = self.ensure_conversation_session(conversation_id)?;
            let pre_resolve_seq = session.next_event_sequence;
            if session.session_id != old_session_id {
                for ApprovalAnswer { decision, .. } in &mut answers {
                    if decision.session_id == old_session_id {
                        decision.session_id = session.session_id.clone();
                    }
                }
            }
            let permission_mode =
                self.effective_mutsuki_permission_mode_for_conversation(conversation_id);
            let model_override = self.conversation_model_override(conversation_id);
            let reasoning_effort = self.conversation_reasoning_effort(conversation_id);
            let last_user_prompt = last_user_prompt_from_session(&session);
            let waiting = waiting_calls(&session);
            let result = if waiting.is_empty() || permission_mode == AgentPermissionMode::ReadOnly {
                let mut reasons = HashMap::new();
                let mut decisions = Vec::with_capacity(answers.len());
                for answer in answers {
                    if let Some(reason) = answer.reason {
                        reasons.insert(answer.decision.action_id.clone(), reason);
                    }
                    decisions.push(answer.decision);
                }
                self.engine.resolve_approval_with_options_and_reasons(
                    &session.session_id,
                    &session.profile_id,
                    turn_id,
                    decisions,
                    permission_mode,
                    model_override.as_deref(),
                    reasoning_effort,
                    reasons,
                    &|| self.is_turn_over(conversation_id),
                )
            } else {
                if waiting[0].0.turn_id != turn_id
                    || !answers.iter().all(|answer| {
                        waiting
                            .iter()
                            .any(|(request, _)| is_answer(&answer.decision, request))
                    })
                {
                    return Err(HarnessError::Agent(
                        "agent.approval.stale: the answer does not match a waiting call".into(),
                    ));
                }
                self.settle_waiting_approvals(
                    conversation_id,
                    &session.session_id,
                    &session.profile_id,
                    permission_mode,
                    AgentRunResult {
                        status: AgentRunStatus::WaitingApproval,
                        messages: session.messages.clone(),
                        steps: Vec::new(),
                        usage: AgentUsage::default(),
                        cost_microunits: 0,
                        output_resource: None,
                        pending_approvals: Vec::new(),
                        pending_interactions: Vec::new(),
                        events: Vec::new(),
                    },
                    answers,
                )
            };
            let result = result.and_then(|result| {
                self.end_waiting_if_stopped(conversation_id, &session.session_id, turn_id, result)
            });
            match result {
                Ok(result) => {
                    if result.status == AgentRunStatus::Completed && !last_user_prompt.is_empty() {
                        self.maybe_auto_extract_memories(
                            conversation_id,
                            &session.session_id,
                            &last_user_prompt,
                            &result,
                        );
                    }
                    self.notify_turn_status_if_needed(&session.session_id, &result.status);
                    self.finish_resumed_turn(conversation_id, &session.session_id, turn_id, result)
                }
                Err(err @ HarnessError::Cancelled { .. }) => {
                    let _ = self.fire_turn_end_hooks(
                        &session.session_id,
                        turn_id,
                        &AgentRunStatus::Cancelled,
                    );
                    Err(err)
                }
                Err(err) => {
                    if let Some(recovered) = self.recover_resume_overflow(
                        conversation_id,
                        &session,
                        (turn_id, pre_resolve_seq),
                        &err,
                    )? {
                        return Ok(recovered);
                    }
                    self.fire_notification_hook(
                        &session.session_id,
                        &format!("Agent turn failed: {err}"),
                    );
                    let _ = self.fire_turn_end_hooks(
                        &session.session_id,
                        turn_id,
                        &AgentRunStatus::Failed,
                    );
                    Err(err)
                }
            }
        })
    }

    pub fn conversation_pending_interactions(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<InteractionRequest>, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        self.engine
            .pending_interactions(binding.agent_session.as_str())
    }

    pub fn submit_conversation_interaction(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        mut resolutions: Vec<InteractionResolution>,
    ) -> Result<AgentRunResult, HarnessError> {
        let _ = self.require_mutable_conversation(conversation_id)?;
        // Before anything changes: a late answer must not touch the turn that the first one resumed.
        let _taken = self
            .engine
            .taken_answers()
            .take(conversation_id, &resolutions)
            .ok_or(HarnessError::AlreadyAnswered)?;
        let pending = self.conversation_pending_interactions(conversation_id)?;
        let is_pending = |resolution: &InteractionResolution| {
            pending.iter().any(|request| {
                request.turn_id == resolution.turn_id
                    && request.version == resolution.version
                    && request.interaction_id == resolution.interaction_id
            })
        };
        if !resolutions.iter().all(is_pending) {
            return Err(HarnessError::AlreadyAnswered);
        }
        let _place = self.enter(conversation_id, turn_id);
        self.track_run(conversation_id, Some(turn_id), |servers| {
            servers?;
            self.unless_agent_is_gone(conversation_id, turn_id)?;
            self.seed_conversation_cost(conversation_id);
            let bindings = self
                .product_store
                .list_bindings_for_conversation(conversation_id)?;
            let old_session_id = bindings
                .first()
                .ok_or_else(|| {
                    HarnessError::Agent(format!(
                        "task `{conversation_id}` has no bound agent session"
                    ))
                })?
                .agent_session
                .as_str()
                .to_owned();

            // If any resolution approves a submitted plan (`PlanConfirm` / `submit_plan`), exit
            // Plan Mode BEFORE resuming so the resumed turn immediately unlocks mutating tools
            // while keeping the exact same session and KV-cached prefix intact.
            let mut plan_approved = false;
            for res in &mut resolutions {
                if resolution_approves_plan(&pending, res) {
                    plan_approved = true;
                    if let Some(obj) = res.response.as_object_mut() {
                        obj.insert(
                            "system_reminder".into(),
                            serde_json::Value::String(plan_mode_approved_reminder().to_owned()),
                        );
                    }
                }
            }
            let plan_modes = self.engine.plan_modes();
            let plan_mode_exit = plan_approved
                .then(|| plan_modes.exit_until_dropped(conversation_id))
                .transpose()?;
            if plan_approved {
                self.engine.run_states().report_change();
            }

            let session = self.ensure_conversation_session(conversation_id)?;
            let pre_resolve_seq = session.next_event_sequence;
            if session.session_id != old_session_id {
                for res in &mut resolutions {
                    if res.session_id == old_session_id {
                        res.session_id = session.session_id.clone();
                    }
                }
            }
            let permission_mode =
                self.effective_mutsuki_permission_mode_for_conversation(conversation_id);
            let model_override = self.conversation_model_override(conversation_id);
            let reasoning_effort = self.conversation_reasoning_effort(conversation_id);
            let last_user_prompt = last_user_prompt_from_session(&session);
            let result = self.engine.resolve_interaction_with_options(
                &session.session_id,
                &session.profile_id,
                turn_id,
                resolutions,
                permission_mode,
                model_override.as_deref(),
                reasoning_effort,
                &|| self.is_turn_over(conversation_id),
            );
            if let Some(exit) = plan_mode_exit
                && self.has_answer_since(&session.session_id, pre_resolve_seq)
            {
                exit.keep();
            }
            match result {
                Ok(result) => {
                    let result = self.settle_waiting_approvals(
                        conversation_id,
                        &session.session_id,
                        &session.profile_id,
                        permission_mode,
                        result,
                        Vec::new(),
                    )?;
                    let result = self.end_waiting_if_stopped(
                        conversation_id,
                        &session.session_id,
                        turn_id,
                        result,
                    )?;
                    if result.status == AgentRunStatus::Completed && !last_user_prompt.is_empty() {
                        self.maybe_auto_extract_memories(
                            conversation_id,
                            &session.session_id,
                            &last_user_prompt,
                            &result,
                        );
                    }
                    self.notify_turn_status_if_needed(&session.session_id, &result.status);
                    self.finish_resumed_turn(conversation_id, &session.session_id, turn_id, result)
                }
                Err(err @ HarnessError::Cancelled { .. }) => {
                    let _ = self.fire_turn_end_hooks(
                        &session.session_id,
                        turn_id,
                        &AgentRunStatus::Cancelled,
                    );
                    Err(err)
                }
                Err(err) => {
                    if let Some(recovered) = self.recover_resume_overflow(
                        conversation_id,
                        &session,
                        (turn_id, pre_resolve_seq),
                        &err,
                    )? {
                        return Ok(recovered);
                    }
                    self.fire_notification_hook(
                        &session.session_id,
                        &format!("Agent turn failed: {err}"),
                    );
                    let _ = self.fire_turn_end_hooks(
                        &session.session_id,
                        turn_id,
                        &AgentRunStatus::Failed,
                    );
                    Err(err)
                }
            }
        })
    }

    /// Whether the agent took an answer at `sequence` or later. Also true if that is unknown, so that
    /// an approved plan is not taken back.
    fn has_answer_since(&self, session_id: &str, sequence: u64) -> bool {
        self.engine.get_session(session_id).map_or(true, |session| {
            session.events.iter().any(|event| {
                event.sequence >= sequence
                    && matches!(event.event, AgentEvent::InteractionResolved { .. })
            })
        })
    }

    fn recover_resume_overflow(
        &self,
        conversation_id: &ConversationId,
        session: &AgentSession,
        (turn_id, pre_resolve_seq): (&str, u64),
        err: &HarnessError,
    ) -> Result<Option<AgentRunResult>, HarnessError> {
        if !is_context_overflow_error(err) {
            return Ok(None);
        }
        let advanced = self
            .engine
            .get_session(&session.session_id)
            .ok()
            .is_some_and(|s| s.next_event_sequence > pre_resolve_seq);
        if !advanced {
            return Ok(None);
        }
        let Ok(completed_tools) =
            self.collect_completed_turn_tool_actions(&session.session_id, pre_resolve_seq)
        else {
            return Ok(None);
        };
        let plan = self.budget_plan_for_conversation(conversation_id, &session.profile_id);
        self.engine
            .push_conversation_status_note(conversation_id, "上下文超出上限，正在自动压缩...");
        let report = self.compact_for_overflow_recovery(
            conversation_id,
            &plan,
            true,
            Some(plan.tail_token_budget),
        )?;
        if !report.compacted {
            return Ok(None);
        }
        self.engine
            .push_conversation_status_note(conversation_id, "上下文已自动压缩，正在继续...");
        let prompt = format_overflow_continuation_prompt(
            "Context was automatically compacted after resolving the pending action.",
            &completed_tools,
            "without repeating already-finished actions.",
        );
        self.unless_turn_over(conversation_id)?;
        let next = self.turn_after(conversation_id, turn_id);
        let sent = SentMessage::going_on(&next);
        self.run_message_as_turn(conversation_id, &prompt, Vec::new(), None, next, sent)
            .map(Some)
    }

    pub fn has_registered_provider(&self) -> bool {
        self.engine.has_registered_provider()
    }

    pub fn conversation_messages(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<AgentMessage>, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        let session = binding.agent_session.as_str();
        recover_missed_for_reading(self.engine, self.product_store, conversation_id, session)?;
        Ok(self.engine.get_session(session)?.messages)
    }

    pub fn conversation_trajectory(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<LiliaTrajectoryView, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            let mut empty =
                LiliaTrajectoryView::empty(format!("unbound:{}", conversation_id.as_str()));
            let profile_id = self.effective_profile_id_for_conversation(conversation_id);
            let plan = self.budget_plan_for_conversation(conversation_id, &profile_id);
            empty.context_window = Some(plan.context_window);
            empty.auto_compact_threshold = Some(plan.auto_compact_threshold);
            return Ok(empty);
        };
        let provider_override = self.conversation_provider_override(conversation_id);
        let model_override = self.conversation_model_override(conversation_id);
        let mut view = self.engine.trajectory_for_conversation_target(
            binding.agent_session.as_str(),
            provider_override.as_deref(),
            model_override.as_deref(),
        )?;
        self.show_waiting_calls(conversation_id, &mut view)?;
        if view.has_approvals() {
            let session = self.engine.get_session(&view.session_id)?;
            view.name_approvals(&approval_lines(self.engine, &session));
        }
        Ok(view)
    }

    pub fn conversation_timeline_projection(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<lilia_contracts::TimelineProjectionEvent>, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        let session = self.engine.get_session(binding.agent_session.as_str())?;
        let mut trajectory =
            LiliaTrajectoryView::from_events(binding.agent_session.as_str(), &session.events);
        self.show_waiting_calls(conversation_id, &mut trajectory)?;
        trajectory.name_approvals(&approval_lines(self.engine, &session));
        Ok(
            crate::timeline_projection::project_trajectory_to_timeline_events(
                conversation_id,
                &binding.agent_session,
                &session.messages,
                Some(&trajectory),
            ),
        )
    }

    pub fn conversation_events(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<AgentEventEnvelope>, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        Ok(self
            .engine
            .get_session(binding.agent_session.as_str())?
            .events)
    }

    pub fn conversation_pending_approvals(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<PendingApproval>, HarnessError> {
        Ok(self
            .conversation_trajectory(conversation_id)?
            .pending_approvals)
    }

    pub fn conversation_subagents(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<SubagentNode>, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        self.engine.subagents(binding.agent_session.as_str())
    }

    pub fn abort_subagent(
        &self,
        conversation_id: &ConversationId,
        subagent_id: &str,
    ) -> Result<bool, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(false);
        };
        self.engine
            .abort_subagent(binding.agent_session.as_str(), subagent_id)
    }

    pub fn spawn_subagent(
        &self,
        conversation_id: &ConversationId,
        request: SubagentSpawnRequest,
    ) -> Result<SubagentExecutionResult, HarnessError> {
        require_readable_workspace(&self.product_store.get_conversation(conversation_id)?)?;
        let session = self.ensure_conversation_session(conversation_id)?;
        let permission_mode = self.effective_permission_mode_for_conversation(conversation_id);
        self.seed_conversation_cost(conversation_id);
        self.engine
            .spawn_subagent(&session.session_id, permission_mode, request)
    }

    pub(crate) fn subagent_overviews(
        &self,
        conversation_id: &ConversationId,
        subagents: &[SubagentNode],
    ) -> BTreeMap<String, SubagentOverview> {
        let Ok(Some(session)) = self.bound_session(conversation_id) else {
            return BTreeMap::new();
        };
        let manager = self.engine.subagent_manager();
        let is_any_unfinished = subagents.iter().any(|one| {
            matches!(
                one.status,
                SubAgentRunStatus::Failed | SubAgentRunStatus::Cancelled
            )
        });
        let refusal = || {
            let access = self.conversation_access_state(conversation_id);
            let refused = access.ok().and_then(refusal_of_access);
            let is_busy = !self.engine.conversation_turns().is_free(conversation_id)
                || self.is_waiting(conversation_id);
            refused.or(is_busy.then_some(SubagentContinueRefusal::ConversationAtWork))
        };
        let refusal = is_any_unfinished.then(refusal).flatten();
        manager.overviews(&session, subagents, refusal)
    }

    /// Lets a subagent that did not finish go on. The next turn of the user gets its result.
    pub fn continue_subagent(
        &self,
        conversation_id: &ConversationId,
        subagent_id: &str,
    ) -> Result<(), HarnessError> {
        if let Some(refusal) = refusal_of_access(self.conversation_access_state(conversation_id)?) {
            return Err(refusal.into());
        }
        self.require_recovered(conversation_id)?;
        require_readable_workspace(&self.product_store.get_conversation(conversation_id)?)?;
        let turns = self.engine.conversation_turns();
        let place = new_turn_id();
        let _place = turns
            .try_enter(conversation_id, &place)
            .filter(|_| !self.is_waiting(conversation_id))
            .ok_or(SubagentContinueRefusal::ConversationAtWork)?;
        let subagents = self.conversation_subagents(conversation_id)?;
        let subagent = subagents
            .iter()
            .find(|subagent| subagent.subagent_id == subagent_id)
            .ok_or_else(|| HarnessError::Agent(format!("unknown subagent `{subagent_id}`")))?;
        match subagent.status {
            SubAgentRunStatus::Failed | SubAgentRunStatus::Cancelled => {}
            SubAgentRunStatus::Queued | SubAgentRunStatus::Running => {
                return Err(SubagentContinueRefusal::AtWork.into());
            }
            SubAgentRunStatus::Completed => {
                return Err(SubagentContinueRefusal::Completed.into());
            }
        }
        // Calls that never returned must not look as if they had not run.
        let log = child_session_id(subagent_id);
        match self.engine.find_session(&log) {
            Ok(Some(session)) => {
                let open = crate::session_store::detect_interrupted_turns(&session);
                self.engine.close_turns_of_subagent(&log, &open)?;
            }
            Err(error) if !error.is_log_lost() => return Err(error),
            // Refused below.
            Ok(None) | Err(_) => {}
        }
        let session = self.ensure_conversation_session(conversation_id)?;
        let permission_mode = self.effective_permission_mode_for_conversation(conversation_id);
        self.seed_conversation_cost(conversation_id);
        self.engine.subagent_manager().continue_subagent(
            &session.session_id,
            subagent_id,
            permission_mode,
            self.engine
                .conversation_stops()
                .watch(conversation_id, self.since),
        )
    }

    pub fn inspect_subagent_worktree_diff(
        &self,
        subagent_id: &str,
    ) -> Result<SubagentWorktreeDiff, HarnessError> {
        self.engine.inspect_subagent_worktree_diff(subagent_id)
    }

    pub fn merge_subagent_worktree(
        &self,
        subagent_id: &str,
        cleanup_after_merge: bool,
    ) -> Result<SubagentWorktreeMergeResult, HarnessError> {
        self.engine
            .merge_subagent_worktree(subagent_id, cleanup_after_merge)
    }

    pub fn cleanup_subagent_worktree(&self, subagent_id: &str) -> Result<bool, HarnessError> {
        self.engine.cleanup_subagent_worktree(subagent_id)
    }

    pub fn list_conversation_checkpoints(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<WorkspaceCheckpointSummary>, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        self.engine
            .list_session_checkpoints(binding.agent_session.as_str())
    }

    pub fn preview_conversation_checkpoint_restore(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<CheckpointRestorePreview, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!(
                "task `{}` has no session checkpoints to preview",
                conversation_id.as_str()
            ))
        })?;
        let session_id = binding.agent_session.as_str();
        let sandbox = self.folder_to_restore(Some(session_id))?;
        self.engine.preview_conversation_checkpoint_restore(
            conversation_id.as_str(),
            session_id,
            turn_id,
            &sandbox,
        )
    }

    pub fn restore_conversation_checkpoint(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.restore_conversation_checkpoint_with_options(conversation_id, turn_id, false)
    }

    pub fn restore_conversation_checkpoint_with_options(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        rewind_conversation: bool,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let choice = RestoreChoice {
            rewind_conversation,
            ..RestoreChoice::default()
        };
        self.restore_conversation_checkpoint_anyway(conversation_id, turn_id, &choice)
    }

    /// Also restores what the preview had listed as kept and `choice` names. Refuses all of it with
    /// [`HarnessError::RestoreOutdated`] if one of those has changed since the preview.
    pub fn restore_conversation_checkpoint_anyway(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        choice: &RestoreChoice,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        let conversation = self.require_mutable_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!(
                "task `{}` has no session checkpoints to restore",
                conversation_id.as_str()
            ))
        })?;
        let session_id = binding.agent_session.as_str().to_owned();
        let sandbox = self.folder_to_restore(Some(&session_id))?;
        let mut restored = self.engine.restore_conversation_checkpoint(
            (conversation_id.as_str(), &session_id),
            turn_id,
            &choice.anyway,
            &sandbox,
        )?;

        // The messages tell what happened to files that are still changed.
        restored.rewind_skipped =
            choice.rewind_conversation && !restored.is_as_told(&choice.staying);
        if choice.rewind_conversation && !restored.rewind_skipped {
            let source = self.engine.get_session(&session_id)?;
            let cut_seq = source
                .events
                .iter()
                .take_while(|env| {
                    env.meta.turn_id.as_deref() != Some(turn_id)
                        && match &env.event {
                            AgentEvent::UserMessage { turn_id: t, .. }
                            | AgentEvent::TurnState { turn_id: t, .. } => t.as_str() != turn_id,
                            _ => true,
                        }
                })
                .last()
                .map(|env| env.sequence);
            let replacement_session = match cut_seq {
                Some(seq) => {
                    let target_session_id = format!("sess-{}", Uuid::new_v4());
                    self.engine.fork_session_with_profile(
                        &source.session_id,
                        &target_session_id,
                        Some(seq),
                        None,
                    )?
                }
                None => self
                    .engine
                    .create_session(&source.profile_id, Some(conversation.title))?,
            };
            let state = ConversationRunState::from_session(&replacement_session);
            let replacement = AgentSessionBinding {
                binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
                conversation_id: conversation_id.clone(),
                agent_session: AgentSessionRef::new(replacement_session.session_id)?,
                profile_id: Some(replacement_session.profile_id),
                revision: ProductRevision::INITIAL,
            };
            self.product_store
                .replace_binding_for_conversation(replacement)?;
            self.clear_interruption(conversation_id);
            let _ = self
                .product_store
                .touch_conversation(conversation_id, now_unix_ms());
            self.engine.run_states().settle(conversation_id, state);
            let dropped = turns_after(&source, cut_seq);
            self.note_dropped_turns(conversation_id, &dropped);
        }

        Ok(restored)
    }

    fn folder_to_restore(
        &self,
        session_id: Option<&str>,
    ) -> Result<WorkspaceSandbox, HarnessError> {
        let sandbox = self.engine.resolve_workspace_sandbox(session_id);
        sandbox
            .map_err(|_| HarnessError::Restore("无法打开项目文件夹，请确认它还在原来的位置".into()))
    }

    /// Brings back the files as they were before the restore `undo_id` if it is the last one. What
    /// has changed since is not overwritten but named in `not_undone`. The messages stay as they are.
    pub fn undo_last_conversation_restore(
        &self,
        conversation_id: &ConversationId,
        undo_id: &str,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.require_mutable_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let session_id = bindings
            .first()
            .map(|binding| binding.agent_session.as_str());
        let sandbox = self.folder_to_restore(session_id)?;
        self.engine
            .undo_last_conversation_restore(conversation_id.as_str(), undo_id, &sandbox)
    }

    fn maybe_auto_extract_memories(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
        prompt: &str,
        result: &AgentRunResult,
    ) {
        let Some(memory_svc) = self.engine.memory_service() else {
            return;
        };
        let Ok(session) = AgentSessionRef::new(session_id) else {
            return;
        };
        let project_id = self
            .product_store
            .get_conversation(conversation_id)
            .ok()
            .map(|conversation| conversation.project_id);
        let assistant_reply = result
            .messages
            .iter()
            .rev()
            .find(|msg| msg.role == AgentRole::Assistant && !msg.content.trim().is_empty())
            .map(|msg| msg.content.as_str())
            .unwrap_or("");
        let _ = memory_svc.extract_and_persist_from_turn(
            Actor::Agent { session },
            project_id.as_ref(),
            Some(conversation_id),
            prompt,
            assistant_reply,
        );
    }
}

fn stop_feedback_prompt(feedback: &str) -> String {
    format!("Hook feedback:\n{feedback}\n\nPlease address this feedback before finishing.")
}

fn normalize_hook_notices(notices: Vec<String>) -> Vec<String> {
    notices
        .into_iter()
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .collect()
}

fn format_hook_denial_reason(
    reason: Option<String>,
    notices: &[String],
    default_reason: &str,
) -> String {
    let mut base = reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or(default_reason)
        .to_owned();
    if !notices.is_empty() {
        base.push_str(" (hook notice: ");
        base.push_str(&notices.join("; "));
        base.push(')');
    }
    base
}

fn is_terminal_run_status(status: &AgentRunStatus) -> bool {
    matches!(
        status,
        AgentRunStatus::Completed | AgentRunStatus::Failed | AgentRunStatus::Cancelled
    )
}

pub(crate) fn stopped() -> HarnessError {
    HarnessError::Cancelled {
        reason: "stopped by the user".into(),
        partial_output: None,
    }
}

/// A name for a message that is sent, and for the turn that it begins.
pub fn new_turn_id() -> String {
    format!("turn-{}", Uuid::new_v4())
}

/// Whether the same may work later although nobody changes anything.
fn is_passing_failure(error: &HarnessError) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    let is_used_up = [
        "insufficient_quota",
        "exceeded your current quota",
        "billing",
    ]
    .iter()
    .any(|reason| text.contains(reason));
    // The answer to what a server cannot take can be a plain 500 as well. If nothing was done, a
    // vain attempt only costs its request.
    let can_pass = error.is_provider_failure()
        || error.http_status() == Some(500) && !error.is_about_the_message();
    can_pass && is_retryable_turn_error(error) && !is_used_up
}

/// The tools of LiliaCode that change nothing but what the agent knows. What others say about
/// themselves is not enough to have them called again without the user.
const ONLY_READS: [&str; 23] = [
    "workspace.read_file",
    "workspace.list_dir",
    "workspace.glob",
    "workspace.search_text",
    "coding.git_status",
    "coding.git_diff",
    "coding.git_worktree_list",
    "coding.code_index",
    "coding.lsp_diagnostics",
    "coding.lsp_definition",
    "coding.lsp_references",
    "coding.lsp_hover",
    "web_search",
    "web_fetch",
    "browser.observe",
    "browser.console_logs",
    "browser.network_logs",
    "task.list",
    "task.get",
    "task.milestones",
    "memory.search",
    "skills.load",
    "todo.write",
];

pub(crate) fn is_retryable_turn_error(err: &HarnessError) -> bool {
    if err.is_cancelled() {
        return false;
    }
    let msg = err.to_string().to_ascii_lowercase();
    if msg.contains("http 401")
        || msg.contains("http 402")
        || msg.contains("http 403")
        || msg.contains("http 400")
        || msg.contains("http 404")
        || msg.contains("http 422")
        || msg.contains("invalid_request")
        || msg.contains("provider_unavailable")
        || msg.contains("credential")
    {
        return false;
    }
    msg.contains("http 429")
        || msg.contains("http 500")
        || msg.contains("http 502")
        || msg.contains("http 503")
        || msg.contains("http 504")
        || msg.contains("http 529")
        || msg.contains("rate_limited")
        || msg.contains("ratelimited")
        || msg.contains("agent.adapter.transport")
        || msg.contains("agent.adapter.retry_exhausted")
        || msg.contains("connection reset")
        || msg.contains("broken pipe")
        || msg.contains("timed out")
        || msg.contains("timeout")
        || msg.contains("time out")
}

pub(crate) fn parse_retry_after_duration(message: &str) -> Option<Duration> {
    let lower = message.to_ascii_lowercase();
    for marker in [
        "retry-after:",
        "retry-after=",
        "retry_after:",
        "retry_after=",
        "retry_after_ms:",
        "retry_after_ms=",
        "retry after ",
        "retry in ",
    ] {
        if let Some(pos) = lower.find(marker) {
            let tail = lower[pos + marker.len()..].trim_start();
            let digits: String = tail
                .chars()
                .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
                .collect();
            if digits.is_empty() {
                continue;
            }
            let unit_tail = tail[digits.len()..].trim_start();
            let secs = digits.parse::<f64>().ok()?;
            if !secs.is_finite() || secs <= 0.0 {
                continue;
            }
            let millis = if unit_tail.starts_with("ms") {
                secs
            } else {
                secs * 1_000.0
            };
            let clamped = (millis as u64).clamp(100, 30_000);
            return Some(Duration::from_millis(clamped));
        }
    }
    None
}

impl HarnessError {
    /// Whether it says that the provider refuses what it was sent.
    fn is_about_the_message(&self) -> bool {
        let text = self.to_string().to_ascii_lowercase();
        is_context_overflow_error(self)
            || [
                "moderation",
                "flagged",
                "content policy",
                "extra usage is required",
            ]
            .iter()
            .any(|reason| text.contains(reason))
    }

    /// The status a model provider answered with instead of a reply.
    fn http_status(&self) -> Option<u16> {
        let Self::Agent(text) = self else {
            return None;
        };
        let text = text.to_ascii_lowercase();
        let (code, message) = text.split_once(": ")?;
        if !matches!(
            code,
            "agent.adapter.http_status" | "agent.adapter.http_error"
        ) {
            return None;
        }
        let (_, rest) = message.split_once("http ")?;
        rest.get(..3)?.parse().ok()
    }

    /// Whether the provider would have failed with any other message too. If that is not known, it
    /// would not.
    fn is_provider_failure(&self) -> bool {
        let Self::Agent(text) = self else {
            return false;
        };
        if self.is_about_the_message() {
            return false;
        }
        let text = text.to_ascii_lowercase();
        let (code, message) = text.split_once(": ").unwrap_or((&text, ""));
        let status = self.http_status();
        match code {
            "agent.adapter.authentication"
            | "agent.adapter.rate_limited"
            | "agent.adapter.retry_exhausted"
            | "agent.adapter.timeout"
            | "agent.adapter.transport" => true,
            "agent.adapter.http_status" | "agent.adapter.http_error" => {
                // Local servers answer a plain 500 to what they cannot take, and a firewall a 403
                // with a page.
                matches!(status, Some(401 | 403 | 408 | 429 | 502..=504 | 529))
                    && !(status == Some(403) && message.contains("<html"))
            }
            _ => code.starts_with("agent.credential.") || is_cost_refusal(&self.to_string()),
        }
    }
}

pub(crate) fn is_context_overflow_error(err: &HarnessError) -> bool {
    if err.is_cancelled() {
        return false;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("context_length_exceeded")
        || msg.contains("maximum context length")
        || msg.contains("prompt is too long")
        || msg.contains("input is too long")
        || msg.contains("too many tokens")
        || msg.contains("exceeds the context window")
        || msg.contains("exceeds the maximum number of tokens")
        || msg.contains("token count exceeds")
        || msg.contains("input token count")
        || msg.contains("context window")
        || msg.contains("context size")
        || msg.contains("num_ctx")
        || msg.contains("token limit exceeded")
        || msg.contains("request too large")
}

fn format_overflow_continuation_prompt(
    lead: &str,
    completed_tools: &[String],
    closing: &str,
) -> String {
    if completed_tools.is_empty() {
        return format!(
            "{lead} Continue from the compacted summary and complete any remaining work {closing}"
        );
    }
    let mut prompt = format!("{lead} Completed actions in the interrupted turn:\n");
    for tool in completed_tools {
        prompt.push_str(&format!("- {tool}\n"));
    }
    prompt.push_str(&format!(
        "Continue from the compacted summary and complete any remaining work {closing}"
    ));
    prompt
}

fn transient_retry_backoff(attempt: usize) -> Duration {
    match attempt {
        0 => Duration::from_millis(500),
        _ => Duration::from_millis(1_500),
    }
}

/// Whether this is the note that a person approved only the criteria of a call. A plugin can take
/// the same id for its context, but not the kind.
pub(crate) fn is_criteria_only_note(provenance: &ContextProvenance) -> bool {
    provenance.provider_id == CRITERIA_ONLY_SOURCE && provenance.source_kind == APPROVAL_KIND
}

/// Whether a person approved only the criteria of the call before. It was asked again because the
/// program was restarted since then.
fn chose_criteria_only(session: &AgentSession, request: &PermissionRequest) -> bool {
    session.events.iter().any(|envelope| {
        matches!(&envelope.event, AgentEvent::ContextInjected { turn_id, provenance, .. }
            if is_criteria_only_note(provenance)
                && *turn_id == request.turn_id
                && provenance.source_id == request.action_id
                && provenance.source_version == request.version.to_string())
    })
}

/// The turns whose message comes after `sequence`.
fn turns_after(session: &AgentSession, sequence: Option<u64>) -> HashSet<&str> {
    let later = session.events.iter();
    let later = later.filter(|env| sequence.is_none_or(|sequence| env.sequence > sequence));
    later
        .filter_map(|env| match &env.event {
            AgentEvent::UserMessage { turn_id, .. } => Some(turn_id.as_str()),
            _ => None,
        })
        .collect()
}

fn last_user_prompt_from_session(session: &AgentSession) -> String {
    session
        .messages
        .iter()
        .rev()
        .find(|msg| msg.role == AgentRole::User)
        .map(|msg| msg.content.trim().to_owned())
        .unwrap_or_default()
}

/// Title of a session nobody has named or written in yet.
pub const DEFAULT_CONVERSATION_TITLE: &str = "新会话";

pub fn is_default_conversation_title(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.is_empty()
        || trimmed == DEFAULT_CONVERSATION_TITLE
        || trimmed.starts_with("Task #")
        || trimmed == "新任务"
        || trimmed.eq_ignore_ascii_case("Untitled Task")
}

fn summarize_prompt_title(prompt: &str) -> Option<String> {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let char_count = collapsed.chars().count();
    if char_count <= 36 {
        Some(collapsed)
    } else {
        let prefix: String = collapsed.chars().take(36).collect();
        Some(format!("{prefix}..."))
    }
}

pub(crate) fn now_unix_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis).unwrap_or(i64::MAX)
}
