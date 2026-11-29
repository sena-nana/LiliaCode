use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    AgentSessionBinding, AgentSessionRef, BindingId, ExpectedRevision, ProductEntity,
    ProductRevision, ProductTask, ProductTaskStatus, Project, ProjectId, TaskId,
};
use lilia_storage::ProductRepository;
use mutsuki_agent_contracts::{
    AgentMessage, AgentPermissionMode, AgentRunRequest, AgentRunResult, AgentRunStatus,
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
        let mut request =
            AgentRunRequest::new(session.profile_id, vec![AgentMessage::user(prompt)]);
        request.session_id = Some(session.session_id);
        request.turn_id = Some(format!("turn-{}", Uuid::new_v4()));
        request.permission_mode = self.default_permission_mode;
        let result = self.engine.run_turn(request)?;
        self.sync_task_status_from_run(task_id, &result.status)?;
        Ok(result)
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

fn now_unix_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis).unwrap_or(i64::MAX)
}
