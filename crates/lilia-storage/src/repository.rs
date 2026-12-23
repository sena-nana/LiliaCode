use lilia_contracts::{
    AgentSessionBinding, ConflictKind, ExpectedRevision, ProductEntity, ProductEntityKind,
    ProductError, ProductResult, ProductRevision, ProductTask, Project, ProjectId, TaskId,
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
    fn create_entity(&self, entity: ProductEntity) -> ProductResult<ProductEntity>;
    fn update_entity(
        &self,
        entity: ProductEntity,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductEntity>;
    fn get_entity(&self, kind: ProductEntityKind, id: &str) -> ProductResult<ProductEntity>;
    fn list_entities(&self, kind: ProductEntityKind) -> ProductResult<Vec<ProductEntity>>;
    fn create_project(&self, project: Project) -> ProductResult<Project>;
    fn update_project(&self, project: Project) -> ProductResult<Project>;
    fn delete_project(&self, project_id: &ProjectId) -> ProductResult<()>;
    fn create_task(&self, task: ProductTask) -> ProductResult<ProductTask>;
    fn update_task(&self, task: ProductTask) -> ProductResult<ProductTask>;
    /// Moves the last activity of a task forward. The revision stays, so this never conflicts with
    /// an edit.
    fn touch_task(&self, task_id: &TaskId, at_ms: i64) -> ProductResult<()>;
    fn delete_task(&self, task_id: &TaskId) -> ProductResult<()>;
    fn get_project(&self, project_id: &ProjectId) -> ProductResult<Project>;
    fn ensure_default_workspace_project(
        &self,
        workspace_path: Option<&str>,
    ) -> ProductResult<Project>;
    fn list_projects(&self) -> ProductResult<Vec<Project>>;
    fn get_task(&self, task_id: &TaskId) -> ProductResult<ProductTask>;
    fn list_tasks(&self) -> ProductResult<Vec<ProductTask>>;
    fn record_binding(&self, binding: AgentSessionBinding) -> ProductResult<AgentSessionBinding>;
    fn list_bindings_for_task(&self, task_id: &TaskId) -> ProductResult<Vec<AgentSessionBinding>>;
    fn find_task_id_by_session(&self, session_id: &str) -> ProductResult<Option<TaskId>>;
    fn replace_binding_for_task(
        &self,
        binding: AgentSessionBinding,
    ) -> ProductResult<AgentSessionBinding>;
    /// Lists imported legacy messages bound to `task_id` in chronological order.
    fn list_legacy_messages_for_task(
        &self,
        _task_id: &TaskId,
    ) -> ProductResult<Vec<crate::LegacyImportedMessage>> {
        Ok(Vec::new())
    }
}
