use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    AgentSessionBinding, AgentSessionRef, BindingId, ExpectedRevision, ProductEntity,
    ProductRevision, ProductTask, ProductTaskStatus, Project, ProjectId, TaskId,
};
use lilia_storage::ProductRepository;
use mutsuki_agent_contracts::{
    AgentEvent, AgentMessage, AgentPermissionMode, AgentRunRequest, AgentRunResult, AgentRunStatus,
    AgentSession, PermissionDecision, PermissionRequest,
};
use uuid::Uuid;

use crate::HarnessError;
use crate::engine::LiliaAgentEngine;
use crate::subagent::SubagentNode;
use crate::trajectory::LiliaTrajectoryView;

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

    pub fn ensure_task_session(&self, task_id: &TaskId) -> Result<AgentSession, HarnessError> {
        let task = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        if let Some(binding) = bindings.first() {
            if let Ok(session) = self.engine.get_session(binding.agent_session.as_str()) {
                return Ok(session);
            }
            let profile_id = binding
                .profile_id
                .as_deref()
                .or(task.agent_profile_id.as_deref())
                .unwrap_or(self.default_profile_id.as_ref());
            let session = self
                .engine
                .create_session(profile_id, Some(task.title.clone()))?;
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

        let profile_id = task
            .agent_profile_id
            .as_deref()
            .unwrap_or(self.default_profile_id.as_ref());
        let session = self
            .engine
            .create_session(profile_id, Some(task.title.clone()))?;
        let binding = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            task_id: task.id.clone(),
            conversation_id: None,
            agent_session: AgentSessionRef::new(session.session_id.clone())?,
            profile_id: Some(session.profile_id.clone()),
            revision: ProductRevision::INITIAL,
        };
        self.product_store.record_binding(binding)?;
        Ok(session)
    }

    pub fn run_task_prompt(
        &self,
        task_id: &TaskId,
        prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        if prompt.trim().is_empty() {
            return Err(HarnessError::Agent("task prompt must not be empty".into()));
        }
        let session = self.ensure_task_session(task_id)?;
        let _ = self.auto_title_task_if_default(task_id, prompt);
        let mut request =
            AgentRunRequest::new(session.profile_id, vec![AgentMessage::user(prompt)]);
        request.session_id = Some(session.session_id);
        request.turn_id = Some(format!("turn-{}", Uuid::new_v4()));
        request.permission_mode = self.default_permission_mode;
        request.stream = true;
        request.provider_hint = self.engine.default_provider_id();
        request.model = self.engine.active_default_model();
        let result = self.engine.run_turn(request)?;
        self.sync_task_status_from_run(task_id, &result.status)?;
        Ok(result)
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

    pub fn regenerate_last_reply(&self, task_id: &TaskId) -> Result<AgentRunResult, HarnessError> {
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
        let Some((last_idx, last_prompt)) = user_messages.last() else {
            return Err(HarnessError::Agent(
                "no user message found to regenerate from".into(),
            ));
        };
        self.edit_and_resend_user_message(task_id, *last_idx, last_prompt)
    }

    pub fn edit_and_resend_user_message(
        &self,
        task_id: &TaskId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        let trimmed = new_prompt.trim();
        if trimmed.is_empty() {
            return Err(HarnessError::Agent("task prompt must not be empty".into()));
        }
        let task = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!("task `{task_id}` has no bound agent session"))
        })?;
        let source = self.engine.get_session(binding.agent_session.as_str())?;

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
                self.engine
                    .fork_session(&source.session_id, &target_session_id, Some(seq))?
            }
            None => self
                .engine
                .create_session(&source.profile_id, Some(task.title.clone()))?,
        };

        let replacement = AgentSessionBinding {
            binding_id: BindingId::new(format!("bind-{}", Uuid::new_v4()))?,
            task_id: task.id.clone(),
            conversation_id: binding.conversation_id.clone(),
            agent_session: AgentSessionRef::new(replacement_session.session_id)?,
            profile_id: Some(replacement_session.profile_id),
            revision: ProductRevision::INITIAL,
        };
        self.product_store.replace_binding_for_task(replacement)?;
        self.run_task_prompt(task_id, trimmed)
    }

    pub fn submit_task_approval(
        &self,
        task_id: &TaskId,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
    ) -> Result<AgentRunResult, HarnessError> {
        let _ = self.product_store.get_task(task_id)?;
        let bindings = self.product_store.list_bindings_for_task(task_id)?;
        let binding = bindings.first().ok_or_else(|| {
            HarnessError::Agent(format!("task `{task_id}` has no bound agent session"))
        })?;
        let result =
            self.engine
                .resolve_approval(binding.agent_session.as_str(), turn_id, decisions)?;
        self.sync_task_status_from_run(task_id, &result.status)?;
        Ok(result)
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
