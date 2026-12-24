use lilia_contracts::{
    AgentSessionBinding, ConflictKind, ConversationId, ConversationWorkspace, ExpectedRevision,
    ProductConversation, ProductEntity, ProductEntityKind, ProductError, ProductResult,
    ProductRevision, ProductTask, ProductWorkflow, ProductWorkflowRun, Project, ProjectId, TaskId,
};

pub fn ensure_expected_revision(
    expected: ExpectedRevision,
    actual: ProductRevision,
) -> ProductResult<()> {
    if expected.matches(actual) {
        Ok(())
    } else {
        Err(ProductError::Conflict {
            conflict: ConflictKind::StaleRevision,
            message: format!(
                "expected revision {}, actual {}",
                expected.get(),
                actual.get()
            ),
        })
    }
}

/// Host-neutral Product Core persistence port.
pub trait ProductRepository: Send + Sync {
    fn get_entity(&self, kind: ProductEntityKind, id: &str) -> ProductResult<ProductEntity>;
    fn list_entities(&self, kind: ProductEntityKind) -> ProductResult<Vec<ProductEntity>>;

    fn create_workflow(&self, workflow: ProductWorkflow) -> ProductResult<ProductWorkflow>;
    /// Stores `workflow` with the revision after `expected`, which the stored one must have.
    fn update_workflow(
        &self,
        workflow: ProductWorkflow,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductWorkflow>;
    fn create_workflow_run(&self, run: ProductWorkflowRun) -> ProductResult<ProductWorkflowRun>;
    /// Stores `run` with the revision after `expected`, which the stored one must have.
    fn update_workflow_run(
        &self,
        run: ProductWorkflowRun,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductWorkflowRun>;

    fn create_project(&self, project: Project) -> ProductResult<Project>;
    fn update_project(&self, project: Project) -> ProductResult<Project>;
    fn delete_project(&self, project_id: &ProjectId) -> ProductResult<()>;
    fn get_project(&self, project_id: &ProjectId) -> ProductResult<Project>;
    fn ensure_default_workspace_project(
        &self,
        workspace_path: Option<&str>,
    ) -> ProductResult<Project>;
    fn list_projects(&self) -> ProductResult<Vec<Project>>;

    fn get_task(&self, task_id: &TaskId) -> ProductResult<ProductTask>;
    fn list_tasks(&self) -> ProductResult<Vec<ProductTask>>;

    fn create_conversation(
        &self,
        conversation: ProductConversation,
    ) -> ProductResult<ProductConversation>;
    fn get_conversation(&self, id: &ConversationId) -> ProductResult<ProductConversation>;
    fn list_conversations(&self) -> ProductResult<Vec<ProductConversation>>;
    fn update_conversation(
        &self,
        conversation: ProductConversation,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductConversation>;
    fn rename_conversation(
        &self,
        id: &ConversationId,
        title: &str,
    ) -> ProductResult<ProductConversation>;
    fn set_conversation_workspace(
        &self,
        id: &ConversationId,
        workspace: ConversationWorkspace,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductConversation>;
    fn touch_conversation(&self, id: &ConversationId, at_ms: i64) -> ProductResult<()>;
    fn set_failure_seen(&self, id: &ConversationId, seen: bool) -> ProductResult<bool>;
    fn delete_conversation(&self, id: &ConversationId) -> ProductResult<()>;
    fn record_binding(&self, binding: AgentSessionBinding) -> ProductResult<AgentSessionBinding>;
    fn replace_binding_for_conversation(
        &self,
        binding: AgentSessionBinding,
    ) -> ProductResult<AgentSessionBinding>;
    fn list_bindings_for_conversation(
        &self,
        id: &ConversationId,
    ) -> ProductResult<Vec<AgentSessionBinding>>;
    fn find_conversation_by_session(
        &self,
        session_id: &str,
    ) -> ProductResult<Option<ConversationId>>;
    /// Lists the legacy messages imported into a conversation in chronological order.
    fn list_legacy_messages_for_conversation(
        &self,
        _id: &ConversationId,
    ) -> ProductResult<Vec<crate::LegacyImportedMessage>> {
        Ok(Vec::new())
    }
}
