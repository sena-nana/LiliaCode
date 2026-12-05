use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    AgentSessionBinding, AgentSessionRef, BindingId, ExpectedRevision, ProductEntity,
    ProductRevision, ProductTask, ProductTaskStatus, Project, ProjectId, TaskId,
};
use lilia_storage::ProductRepository;
use mutsuki_agent_contracts::{
    AGENT_MESSAGE_CONTEXT_INJECTIONS_META, AgentContentPart, AgentEvent, AgentEventEnvelope,
    AgentEventMeta, AgentMessage, AgentPermissionMode, AgentRole, AgentRunRequest, AgentRunResult,
    AgentRunStatus, AgentSession, InteractionRequest, InteractionResolution, PermissionDecision,
    PermissionRequest,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::HarnessError;
use crate::compact::{
    ContextCompactionOptions, ContextCompactionReport, build_compacted_events,
    build_compaction_summary_message, build_deterministic_summary, build_model_compaction_prompt,
    estimate_messages_tokens, partition_session_for_compaction,
};
use crate::engine::LiliaAgentEngine;
use crate::plan_mode::{plan_profile_id_for, resolution_approves_plan};
use crate::subagent::{SubagentExecutionResult, SubagentNode, SubagentSpawnRequest};
use crate::trajectory::LiliaTrajectoryView;

/// Result of phase 1 of a two-phase regenerate or edit-and-resend turn.
///
/// The task binding in `product.db` already points to `session_id`, so callers can call
/// `subscribe_session_stream(&prepared.session_id)` BEFORE executing `run_prepared_turn(&prepared)`
/// without losing any live `ReasoningDelta`, `MessageDelta`, or tool events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreparedTaskTurn {
    pub task_id: TaskId,
    pub session_id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<AgentContentPart>,
    pub user_turn_index: usize,
}

/// Task-first bridge over [`ProductRepository`] (`product.db`) and [`LiliaAgentEngine`] (`sessions.sqlite3`).
pub struct LiliaTaskBridge<'a> {
    product_store: &'a dyn ProductRepository,
    engine: &'a LiliaAgentEngine,
    default_profile_id: Cow<'a, str>,
    default_permission_mode: AgentPermissionMode,
}

impl<'a> LiliaTaskBridge<'a> {
    pub fn new(
        product_store: &'a dyn ProductRepository,
        engine: &'a LiliaAgentEngine,
        default_profile_id: impl Into<Cow<'a, str>>,
        default_permission_mode: AgentPermissionMode,
    ) -> Self {
        Self {
            product_store,
            engine,
            default_profile_id: default_profile_id.into(),
            default_permission_mode,
        }
    }

    fn effective_profile_id_for_task(&self, task_id: &TaskId) -> String {
        if self.is_task_plan_mode(task_id) {
            plan_profile_id_for(self.default_profile_id.as_ref())
        } else {
            self.default_profile_id.as_ref().to_owned()
        }
    }

    fn effective_permission_mode_for_task(&self, task_id: &TaskId) -> AgentPermissionMode {
        if self.is_task_plan_mode(task_id) {
            AgentPermissionMode::ReadOnly
        } else {
            self.default_permission_mode
        }
    }

    pub fn create_project(
        &self,
        name: &str,
        workspace_path: Option<&str>,
    ) -> Result<Project, HarnessError> {
        let project_id = ProjectId::new(format!("proj-{}", Uuid::new_v4()))?;
        let mut project = Project::new(project_id, name)?;
        project.workspace_path = workspace_path
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        Ok(self.product_store.create_project(project)?)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, HarnessError> {
        Ok(self.product_store.list_projects()?)
    }

    pub fn create_task(
        &self,
        project_id: Option<&ProjectId>,
        title: &str,
    ) -> Result<ProductTask, HarnessError> {
        if let Some(pid) = project_id {
            let _ = self.product_store.get_project(pid)?;
        }
        let task_id = TaskId::new(format!("task-{}", Uuid::new_v4()))?;
        let mut task = ProductTask::new(task_id, project_id.cloned(), title)?;
        let now = now_unix_ms();
        task.created_at = now;
        task.updated_at = now;
        Ok(self.product_store.create_task(task)?)
    }

    pub fn list_tasks(&self) -> Result<Vec<ProductTask>, HarnessError> {
        Ok(self.product_store.list_tasks()?)
    }

    pub fn is_task_plan_mode(&self, task_id: &TaskId) -> bool {
        self.engine.plan_modes().is_enabled(task_id)
    }

    pub fn set_task_plan_mode(&self, task_id: &TaskId, enabled: bool) -> Result<(), HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        self.engine.plan_modes().set_enabled(task_id, enabled)?;
        if !self
            .product_store
            .list_bindings_for_task(task_id)?
            .is_empty()
        {
            let _ = self.ensure_task_session(task_id)?;
        }
        Ok(())
    }

    pub fn ensure_task_session(&self, task_id: &TaskId) -> Result<AgentSession, HarnessError> {
        let task = self.product_store.get_task(task_id)?;
        let target_profile_id = self.effective_profile_id_for_task(task_id);
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        if let Some(binding) = bindings.first() {
            if let Ok(session) = self.engine.get_session(binding.agent_session.as_str()) {
                if session.profile_id == target_profile_id {
                    return Ok(session);
                }
                let migrated = self
                    .engine
                    .rebind_session_profile(&session.session_id, &target_profile_id)?;
                let replacement = AgentSessionBinding {
                    binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
                    task_id: task.id.clone(),
                    conversation_id: binding.conversation_id.clone(),
                    agent_session: AgentSessionRef::new(migrated.session_id.clone())?,
                    profile_id: Some(migrated.profile_id.clone()),
                    revision: ProductRevision::INITIAL,
                };
                self.product_store.replace_binding_for_task(replacement)?;
                return Ok(migrated);
            }
            let session = self
                .engine
                .create_session(&target_profile_id, Some(task.title.clone()))?;
            let replacement = AgentSessionBinding {
                binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
                task_id: task.id.clone(),
                conversation_id: binding.conversation_id.clone(),
                agent_session: AgentSessionRef::new(session.session_id.clone())?,
                profile_id: Some(session.profile_id.clone()),
                revision: ProductRevision::INITIAL,
            };
            self.product_store.replace_binding_for_task(replacement)?;
            return Ok(session);
        }

        let mut session = self
            .engine
            .create_session(&target_profile_id, Some(task.title.clone()))?;
        if let Ok(legacy_msgs) = self.product_store.list_legacy_messages_for_task(task_id)
            && !legacy_msgs.is_empty()
        {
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
            if !hydrated_messages.is_empty()
                && let Ok(updated) = self.engine.append_session_history(
                    &session.session_id,
                    hydrated_messages,
                    hydrated_events,
                    has_user,
                )
            {
                session = updated;
            }
        }
        let binding = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            task_id: task.id.clone(),
            conversation_id: None,
            agent_session: AgentSessionRef::new(session.session_id.clone())?,
            profile_id: Some(session.profile_id.clone()),
            revision: ProductRevision::INITIAL,
        };
        self.product_store.record_binding(binding)?;
        self.fire_session_start_hooks(&session.session_id, task_id);
        Ok(session)
    }

    fn fire_session_start_hooks(&self, session_id: &str, task_id: &TaskId) {
        let ws = self.engine.resolve_effective_workspace(Some(session_id));
        if let Ok(hooks) = self.engine.hook_engine(ws.as_deref()) {
            let _ = hooks.run_session_start(
                session_id,
                serde_json::json!({ "task_id": task_id.as_str() }),
            );
        }
    }

    fn fire_turn_end_hooks(&self, session_id: &str, turn_id: &str, status: &AgentRunStatus) {
        let ws = self.engine.resolve_effective_workspace(Some(session_id));
        if let Ok(hooks) = self.engine.hook_engine(ws.as_deref()) {
            let _ = hooks.run_turn_end(
                session_id,
                turn_id,
                serde_json::json!({ "status": format!("{status:?}") }),
            );
        }
    }

    pub fn run_task_prompt(
        &self,
        task_id: &TaskId,
        prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        self.run_task_prompt_with_parts(task_id, prompt, Vec::new())
    }

    pub fn run_task_prompt_with_parts(
        &self,
        task_id: &TaskId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<AgentRunResult, HarnessError> {
        if prompt.trim().is_empty() && parts.is_empty() {
            return Err(HarnessError::Agent("task prompt must not be empty".into()));
        }
        let session = self.ensure_task_session(task_id)?;
        if !prompt.trim().is_empty() {
            let _ = self.auto_title_task_if_default(task_id, prompt);
        }
        let mut user_message = AgentMessage::user(prompt).with_parts(parts);
        let prefix_injections = self.engine.profile_system_injections(&session.profile_id);
        if !prefix_injections.is_empty()
            && let Ok(encoded) = serde_json::to_value(prefix_injections)
        {
            user_message.metadata = Some(serde_json::json!({
                AGENT_MESSAGE_CONTEXT_INJECTIONS_META: encoded,
            }));
        }
        let turn_id = format!("turn-{}", Uuid::new_v4());
        let session_id = session.session_id.clone();
        let mut request = AgentRunRequest::new(session.profile_id.clone(), vec![user_message]);
        request.session_id = Some(session.session_id);
        request.turn_id = Some(turn_id.clone());
        request.permission_mode = self.effective_permission_mode_for_task(task_id);
        request.stream = true;
        request.provider_hint = self.engine.default_provider_id();
        request.model = self.engine.effective_model_for_profile(&session.profile_id);
        match self.engine.run_turn(request) {
            Ok(result) => {
                self.sync_task_status_from_run(task_id, &result.status)?;
                if result.status == AgentRunStatus::Completed {
                    self.maybe_auto_extract_memories(task_id, prompt, &result);
                }
                if is_terminal_run_status(&result.status) {
                    self.fire_turn_end_hooks(&session_id, &turn_id, &result.status);
                }
                Ok(result)
            }
            Err(err @ HarnessError::Cancelled { .. }) => {
                let _ = self.sync_task_status_from_run(task_id, &AgentRunStatus::Cancelled);
                self.fire_turn_end_hooks(&session_id, &turn_id, &AgentRunStatus::Cancelled);
                Err(err)
            }
            Err(err) => {
                self.fire_turn_end_hooks(&session_id, &turn_id, &AgentRunStatus::Failed);
                Err(err)
            }
        }
    }

    pub fn run_prepared_turn(
        &self,
        prepared: &PreparedTaskTurn,
    ) -> Result<AgentRunResult, HarnessError> {
        self.run_task_prompt_with_parts(&prepared.task_id, &prepared.prompt, prepared.parts.clone())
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

    pub fn rename_task(
        &self,
        task_id: &TaskId,
        new_title: &str,
    ) -> Result<ProductTask, HarnessError> {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return Err(HarnessError::Agent("task title must not be empty".into()));
        }
        let mut task = self.product_store.get_task(task_id)?;
        task.title = trimmed.to_owned();
        task.updated_at = now_unix_ms();
        Ok(self.product_store.update_task(task)?)
    }

    pub fn delete_task(&self, task_id: &TaskId) -> Result<(), HarnessError> {
        if let Ok(bindings) = self.product_store.list_bindings_for_task(task_id) {
            for binding in bindings {
                let _ = self
                    .engine
                    .interrupt_session(binding.agent_session.as_str());
            }
        }
        let _ = self.engine.plan_modes().remove_task(task_id);
        Ok(self.product_store.delete_task(task_id)?)
    }

    pub fn auto_title_task_if_default(
        &self,
        task_id: &TaskId,
        prompt: &str,
    ) -> Result<Option<ProductTask>, HarnessError> {
        let task = self.product_store.get_task(task_id)?;
        if !is_default_task_title(&task.title) {
            return Ok(None);
        }
        let Some(candidate) = summarize_prompt_title(prompt) else {
            return Ok(None);
        };
        if candidate == task.title {
            return Ok(None);
        }
        self.rename_task(task_id, &candidate).map(Some)
    }

    pub fn interrupt_task(&self, task_id: &TaskId) -> Result<bool, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(false);
        };
        self.engine
            .interrupt_session(binding.agent_session.as_str())
    }

    /// Phase 1 of streaming regenerate: forks/creates the target session truncated before
    /// `user_turn_index` (or the last user turn when `None`) and rebinds `task_id` to it.
    ///
    /// Callers can subscribe to `prepared.session_id` before running `run_prepared_turn(&prepared)`
    /// so live streaming events are received without loss.
    pub fn prepare_regenerate_session(
        &self,
        task_id: &TaskId,
        user_turn_index: Option<usize>,
    ) -> Result<PreparedTaskTurn, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!("task `{task_id}` has no bound agent session"))
        })?;
        let session = self.engine.get_session(binding.agent_session.as_str())?;
        let user_messages: Vec<(usize, String)> = session
            .events
            .iter()
            .filter_map(|env| match &env.event {
                AgentEvent::UserMessage { content, .. } => Some(content.clone()),
                _ => None,
            })
            .enumerate()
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
        let prompt = user_messages[target_idx].1.clone();
        let original_parts = session
            .messages
            .iter()
            .filter(|msg| msg.role == AgentRole::User)
            .nth(target_idx)
            .map(|msg| msg.parts.clone())
            .unwrap_or_default();
        self.prepare_edit_session_with_parts(task_id, target_idx, &prompt, original_parts)
    }

    /// Phase 1 of streaming edit-and-resend: forks/creates the target session truncated before
    /// `user_turn_index` and rebinds `task_id` to it.
    pub fn prepare_edit_session(
        &self,
        task_id: &TaskId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<PreparedTaskTurn, HarnessError> {
        self.prepare_edit_session_with_parts(task_id, user_turn_index, new_prompt, Vec::new())
    }

    pub fn prepare_edit_session_with_parts(
        &self,
        task_id: &TaskId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<PreparedTaskTurn, HarnessError> {
        let trimmed = new_prompt.trim();
        if trimmed.is_empty() && parts.is_empty() {
            return Err(HarnessError::Agent("task prompt must not be empty".into()));
        }
        let task = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!("task `{task_id}` has no bound agent session"))
        })?;
        let source = self.engine.get_session(binding.agent_session.as_str())?;
        let target_profile_id = self.effective_profile_id_for_task(task_id);

        let user_turns: Vec<(u64, &str)> = source
            .events
            .iter()
            .filter_map(|env| match &env.event {
                AgentEvent::UserMessage { turn_id, .. } => Some((env.sequence, turn_id.as_str())),
                _ => None,
            })
            .collect();
        if user_turn_index >= user_turns.len() {
            return Err(HarnessError::Agent(format!(
                "user turn index {user_turn_index} out of bounds ({} user turns)",
                user_turns.len()
            )));
        }
        let target_turn_id = user_turns[user_turn_index].1;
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
                .create_session(&target_profile_id, Some(task.title.clone()))?,
        };

        let replacement = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            task_id: task.id.clone(),
            conversation_id: binding.conversation_id.clone(),
            agent_session: AgentSessionRef::new(replacement_session.session_id.clone())?,
            profile_id: Some(replacement_session.profile_id),
            revision: ProductRevision::INITIAL,
        };
        self.product_store.replace_binding_for_task(replacement)?;

        Ok(PreparedTaskTurn {
            task_id: task.id,
            session_id: replacement_session.session_id,
            prompt: trimmed.to_owned(),
            parts,
            user_turn_index,
        })
    }

    pub fn regenerate_last_reply(&self, task_id: &TaskId) -> Result<AgentRunResult, HarnessError> {
        let prepared = self.prepare_regenerate_session(task_id, None)?;
        self.run_prepared_turn(&prepared)
    }

    pub fn regenerate_from_user_turn(
        &self,
        task_id: &TaskId,
        user_turn_index: usize,
    ) -> Result<AgentRunResult, HarnessError> {
        let prepared = self.prepare_regenerate_session(task_id, Some(user_turn_index))?;
        self.run_prepared_turn(&prepared)
    }

    pub fn edit_and_resend_user_message(
        &self,
        task_id: &TaskId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        let prepared = self.prepare_edit_session(task_id, user_turn_index, new_prompt)?;
        self.run_prepared_turn(&prepared)
    }

    pub fn edit_and_resend_user_message_with_parts(
        &self,
        task_id: &TaskId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<AgentRunResult, HarnessError> {
        let prepared =
            self.prepare_edit_session_with_parts(task_id, user_turn_index, new_prompt, parts)?;
        self.run_prepared_turn(&prepared)
    }

    /// Creates a new [`ProductTask`] in `product.db` bound to a forked Mutsuki session.
    ///
    /// When `at_user_turn_index` is `Some(idx)`, forks through (inclusive of) user turn `idx`.
    /// When `None`, forks the full conversation history.
    pub fn fork_task(
        &self,
        task_id: &TaskId,
        at_user_turn_index: Option<usize>,
    ) -> Result<ProductTask, HarnessError> {
        let source_task = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let source_plan_mode = self.is_task_plan_mode(task_id);
        let fork_title = format!("{} (Fork)", source_task.title);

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
            let target_profile_id = if source_plan_mode {
                plan_profile_id_for(self.default_profile_id.as_ref())
            } else {
                self.default_profile_id.as_ref().to_owned()
            };
            Some(self.engine.fork_session_with_profile(
                &source.session_id,
                &target_session_id,
                cut_seq,
                Some(&target_profile_id),
            )?)
        } else {
            if let Some(idx) = at_user_turn_index {
                return Err(HarnessError::Agent(format!(
                    "user turn index {idx} out of bounds (task `{task_id}` has no bound session)"
                )));
            }
            None
        };

        let new_task = self.create_task(source_task.project_id.as_ref(), &fork_title)?;
        if source_plan_mode {
            let _ = self.engine.plan_modes().set_enabled(&new_task.id, true);
        }
        if let Some(session) = forked_session {
            let binding = AgentSessionBinding {
                binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
                task_id: new_task.id.clone(),
                conversation_id: None,
                agent_session: AgentSessionRef::new(session.session_id)?,
                profile_id: Some(session.profile_id),
                revision: ProductRevision::INITIAL,
            };
            self.product_store.record_binding(binding)?;
        }
        Ok(new_task)
    }

    /// Compacts earlier turns of `task_id`'s session into a concise summary message inside a new
    /// forked session while preserving recent turns and leaving the original session intact in
    /// durable storage.
    pub fn compact_task_session(
        &self,
        task_id: &TaskId,
    ) -> Result<ContextCompactionReport, HarnessError> {
        self.compact_task_session_with_options(task_id, ContextCompactionOptions::default())
    }

    pub fn compact_task_session_with_options(
        &self,
        task_id: &TaskId,
        options: ContextCompactionOptions,
    ) -> Result<ContextCompactionReport, HarnessError> {
        let task = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!("task `{task_id}` has no bound agent session"))
        })?;
        let source = self.engine.get_session(binding.agent_session.as_str())?;
        let original_message_count = source.messages.len();
        let original_estimated_tokens = estimate_messages_tokens(&source.messages);

        let Some(split) = partition_session_for_compaction(&source, options.keep_recent_turns)
        else {
            let turn_count = source
                .messages
                .iter()
                .filter(|m| m.role == AgentRole::User)
                .count();
            return Ok(ContextCompactionReport {
                task_id: task.id,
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

        let target_profile_id = self.effective_profile_id_for_task(task_id);
        let summary = if options.use_model_summary && self.engine.has_registered_provider() {
            let prompt =
                build_model_compaction_prompt(&split.earlier_messages, options.max_summary_chars);
            self.engine
                .summarize_messages_with_model(&target_profile_id, &prompt)
                .ok()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| {
                    build_deterministic_summary(&split.earlier_messages, options.max_summary_chars)
                })
        } else {
            build_deterministic_summary(&split.earlier_messages, options.max_summary_chars)
        };

        let summary_msg = build_compaction_summary_message(
            &source.session_id,
            split.summarized_turns,
            split.preserved_turns,
            original_message_count,
            &summary,
        );
        let mut compacted_messages = Vec::with_capacity(split.recent_messages.len() + 1);
        compacted_messages.push(summary_msg);
        compacted_messages.extend(split.recent_messages);

        let compacted_events = build_compacted_events(
            "pending",
            &source.session_id,
            split.summarized_turns,
            &summary,
            &split.recent_events,
        );
        let compacted_estimated_tokens = estimate_messages_tokens(&compacted_messages);
        let compacted_message_count = compacted_messages.len();

        let compacted_session = self.engine.create_compacted_session(
            &target_profile_id,
            source.title.clone().or_else(|| Some(task.title.clone())),
            compacted_messages,
            compacted_events,
        )?;

        let replacement = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            task_id: task.id.clone(),
            conversation_id: binding.conversation_id.clone(),
            agent_session: AgentSessionRef::new(compacted_session.session_id.clone())?,
            profile_id: Some(compacted_session.profile_id),
            revision: ProductRevision::INITIAL,
        };
        self.product_store.replace_binding_for_task(replacement)?;

        Ok(ContextCompactionReport {
            task_id: task.id,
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

    pub fn submit_task_approval(
        &self,
        task_id: &TaskId,
        turn_id: &str,
        mut decisions: Vec<PermissionDecision>,
    ) -> Result<AgentRunResult, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let old_session_id = bindings
            .first()
            .ok_or_else(|| {
                HarnessError::Agent(format!("task `{task_id}` has no bound agent session"))
            })?
            .agent_session
            .as_str()
            .to_owned();
        let session = self.ensure_task_session(task_id)?;
        if session.session_id != old_session_id {
            for decision in &mut decisions {
                if decision.session_id == old_session_id {
                    decision.session_id = session.session_id.clone();
                }
            }
        }
        let permission_mode = self.effective_permission_mode_for_task(task_id);
        let last_user_prompt = last_user_prompt_from_session(&session);
        match self.engine.resolve_approval_with_profile(
            &session.session_id,
            &session.profile_id,
            turn_id,
            decisions,
            permission_mode,
        ) {
            Ok(result) => {
                self.sync_task_status_from_run(task_id, &result.status)?;
                if result.status == AgentRunStatus::Completed && !last_user_prompt.is_empty() {
                    self.maybe_auto_extract_memories(task_id, &last_user_prompt, &result);
                }
                if is_terminal_run_status(&result.status) {
                    self.fire_turn_end_hooks(&session.session_id, turn_id, &result.status);
                }
                Ok(result)
            }
            Err(err @ HarnessError::Cancelled { .. }) => {
                let _ = self.sync_task_status_from_run(task_id, &AgentRunStatus::Cancelled);
                self.fire_turn_end_hooks(&session.session_id, turn_id, &AgentRunStatus::Cancelled);
                Err(err)
            }
            Err(err) => {
                self.fire_turn_end_hooks(&session.session_id, turn_id, &AgentRunStatus::Failed);
                Err(err)
            }
        }
    }

    pub fn task_pending_interactions(
        &self,
        task_id: &TaskId,
    ) -> Result<Vec<InteractionRequest>, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        self.engine
            .pending_interactions(binding.agent_session.as_str())
    }

    pub fn submit_task_interaction(
        &self,
        task_id: &TaskId,
        turn_id: &str,
        mut resolutions: Vec<InteractionResolution>,
    ) -> Result<AgentRunResult, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let old_session_id = bindings
            .first()
            .ok_or_else(|| {
                HarnessError::Agent(format!("task `{task_id}` has no bound agent session"))
            })?
            .agent_session
            .as_str()
            .to_owned();

        // If any resolution approves a submitted plan (`PlanConfirm` / `submit_plan`), exit
        // Plan Mode BEFORE rebinding so the resumed turn immediately switches to the active
        // execution profile and unlocks mutating tools.
        let pending = self.engine.pending_interactions(&old_session_id)?;
        if resolutions
            .iter()
            .any(|res| resolution_approves_plan(&pending, res))
        {
            self.engine.plan_modes().set_enabled(task_id, false)?;
        }

        let session = self.ensure_task_session(task_id)?;
        if session.session_id != old_session_id {
            for res in &mut resolutions {
                if res.session_id == old_session_id {
                    res.session_id = session.session_id.clone();
                }
            }
        }
        let permission_mode = self.effective_permission_mode_for_task(task_id);
        let last_user_prompt = last_user_prompt_from_session(&session);
        match self.engine.resolve_interaction_with_profile(
            &session.session_id,
            &session.profile_id,
            turn_id,
            resolutions,
            permission_mode,
        ) {
            Ok(result) => {
                self.sync_task_status_from_run(task_id, &result.status)?;
                if result.status == AgentRunStatus::Completed && !last_user_prompt.is_empty() {
                    self.maybe_auto_extract_memories(task_id, &last_user_prompt, &result);
                }
                if is_terminal_run_status(&result.status) {
                    self.fire_turn_end_hooks(&session.session_id, turn_id, &result.status);
                }
                Ok(result)
            }
            Err(err @ HarnessError::Cancelled { .. }) => {
                let _ = self.sync_task_status_from_run(task_id, &AgentRunStatus::Cancelled);
                self.fire_turn_end_hooks(&session.session_id, turn_id, &AgentRunStatus::Cancelled);
                Err(err)
            }
            Err(err) => {
                self.fire_turn_end_hooks(&session.session_id, turn_id, &AgentRunStatus::Failed);
                Err(err)
            }
        }
    }

    pub fn has_registered_provider(&self) -> bool {
        self.engine.has_registered_provider()
    }

    pub fn task_messages(&self, task_id: &TaskId) -> Result<Vec<AgentMessage>, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        Ok(self
            .engine
            .get_session(binding.agent_session.as_str())?
            .messages)
    }

    pub fn task_trajectory(&self, task_id: &TaskId) -> Result<LiliaTrajectoryView, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(LiliaTrajectoryView::empty(format!(
                "unbound:{}",
                task_id.as_str()
            )));
        };
        self.engine.trajectory(binding.agent_session.as_str())
    }

    pub fn task_timeline_projection(
        &self,
        task_id: &TaskId,
    ) -> Result<Vec<lilia_contracts::TimelineProjectionEvent>, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        let session = self.engine.get_session(binding.agent_session.as_str())?;
        let trajectory = LiliaTrajectoryView::from_events(
            binding.agent_session.as_str(),
            &session.events,
        );
        Ok(crate::timeline_projection::project_trajectory_to_timeline_events(
            task_id,
            &binding.agent_session,
            &session.messages,
            Some(&trajectory),
        ))
    }

    pub fn task_events(&self, task_id: &TaskId) -> Result<Vec<AgentEventEnvelope>, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        Ok(self
            .engine
            .get_session(binding.agent_session.as_str())?
            .events)
    }

    pub fn task_pending_approvals(
        &self,
        task_id: &TaskId,
    ) -> Result<Vec<PermissionRequest>, HarnessError> {
        Ok(self.task_trajectory(task_id)?.pending_approvals)
    }

    pub fn task_subagents(&self, task_id: &TaskId) -> Result<Vec<SubagentNode>, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(Vec::new());
        };
        self.engine.subagents(binding.agent_session.as_str())
    }

    pub fn abort_subagent(
        &self,
        task_id: &TaskId,
        subagent_id: &str,
    ) -> Result<bool, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(false);
        };
        self.engine
            .abort_subagent(binding.agent_session.as_str(), subagent_id)
    }

    pub fn spawn_subagent(
        &self,
        task_id: &TaskId,
        request: SubagentSpawnRequest,
    ) -> Result<SubagentExecutionResult, HarnessError> {
        let session = self.ensure_task_session(task_id)?;
        let permission_mode = self.effective_permission_mode_for_task(task_id);
        self.engine
            .spawn_subagent(&session.session_id, permission_mode, request)
    }

    fn maybe_auto_extract_memories(&self, task_id: &TaskId, prompt: &str, result: &AgentRunResult) {
        let Some(memory_svc) = self.engine.memory_service() else {
            return;
        };
        let project_id = self
            .product_store
            .get_task(task_id)
            .ok()
            .and_then(|task| task.project_id.map(|pid| pid.as_str().to_owned()));
        let assistant_reply = result
            .messages
            .iter()
            .rev()
            .find(|msg| msg.role == AgentRole::Assistant && !msg.content.trim().is_empty())
            .map(|msg| msg.content.as_str())
            .unwrap_or("");
        let _ = memory_svc.extract_and_persist_from_turn(
            project_id.as_deref(),
            Some(task_id.as_str()),
            prompt,
            assistant_reply,
        );
    }

    fn sync_task_status_from_run(
        &self,
        task_id: &TaskId,
        run_status: &AgentRunStatus,
    ) -> Result<(), HarnessError> {
        let mut task = self.product_store.get_task(task_id)?;
        let target_status = match run_status {
            AgentRunStatus::Completed => ProductTaskStatus::Done,
            AgentRunStatus::WaitingApproval | AgentRunStatus::WaitingInteraction => {
                ProductTaskStatus::Waiting
            }
            AgentRunStatus::Cancelled => ProductTaskStatus::Cancelled,
            AgentRunStatus::Failed | AgentRunStatus::BudgetExceeded => ProductTaskStatus::Blocked,
        };
        if task.status != target_status {
            let expected = ExpectedRevision::new(task.revision.get())?;
            task.status = target_status;
            task.updated_at = now_unix_ms();
            let _ = self
                .product_store
                .update_entity(ProductEntity::Task(task), expected)?;
        }
        Ok(())
    }
}

fn is_terminal_run_status(status: &AgentRunStatus) -> bool {
    matches!(
        status,
        AgentRunStatus::Completed | AgentRunStatus::Failed | AgentRunStatus::Cancelled
    )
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

fn is_default_task_title(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.is_empty()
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

fn now_unix_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis).unwrap_or(i64::MAX)
}
