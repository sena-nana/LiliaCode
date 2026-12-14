use lilia_contracts::{
    AgentSessionBinding, ConflictKind, ExpectedRevision, Page, PageRequest, ProductCommandMeta,
    ProductCommandResult, ProductEntity, ProductEntityKind, ProductError, ProductEvent,
    ProductProjectArchiveInput, ProductProjectArchiveOutcome, ProductProjectRemovalOutcome,
    ProductProjectReorderEntry, ProductProjectReorderOutcome, ProductResult, ProductRevision,
    ProductTask, ProductTaskArchiveInput, ProductTaskArchiveOutcome, ProductTaskHandoffImport,
    ProductTaskHandoffRecord, ProductTaskMoveInput, ProductTaskMoveOutcome,
    ProductTaskReorderEntry, ProductTaskReorderOutcome, Project, ProjectId, TaskId,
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
    fn find_artifact_by_content_hash(
        &self,
        task_id: &TaskId,
        content_hash: &str,
    ) -> ProductResult<Option<lilia_contracts::ProductArtifact>>;
    fn create_entity_command(
        &self,
        meta: &ProductCommandMeta,
        entity: ProductEntity,
        action: &str,
    ) -> ProductResult<ProductCommandResult<ProductEntity>>;
    fn update_entity_command(
        &self,
        meta: &ProductCommandMeta,
        entity: ProductEntity,
        action: &str,
    ) -> ProductResult<ProductCommandResult<ProductEntity>>;
    fn remove_project_command(
        &self,
        meta: &ProductCommandMeta,
        project_id: &ProjectId,
        removed_at: i64,
    ) -> ProductResult<ProductCommandResult<ProductProjectRemovalOutcome>>;
    fn archive_project_command(
        &self,
        meta: &ProductCommandMeta,
        input: &ProductProjectArchiveInput,
    ) -> ProductResult<ProductCommandResult<ProductProjectArchiveOutcome>>;
    fn set_task_archived_command(
        &self,
        meta: &ProductCommandMeta,
        input: &ProductTaskArchiveInput,
    ) -> ProductResult<ProductCommandResult<ProductTaskArchiveOutcome>>;
    fn reorder_projects_command(
        &self,
        meta: &ProductCommandMeta,
        entries: &[ProductProjectReorderEntry],
    ) -> ProductResult<ProductCommandResult<ProductProjectReorderOutcome>>;
    fn reorder_tasks_command(
        &self,
        meta: &ProductCommandMeta,
        entries: &[ProductTaskReorderEntry],
    ) -> ProductResult<ProductCommandResult<ProductTaskReorderOutcome>>;
    fn move_task_command(
        &self,
        meta: &ProductCommandMeta,
        input: &ProductTaskMoveInput,
    ) -> ProductResult<ProductCommandResult<ProductTaskMoveOutcome>>;
    fn product_events(&self, request: &PageRequest) -> ProductResult<Page<ProductEvent>>;
    fn create_project(&self, project: Project) -> ProductResult<Project>;
    fn update_project(&self, project: Project) -> ProductResult<Project>;
    fn delete_project(&self, project_id: &ProjectId) -> ProductResult<()>;
    fn create_task(&self, task: ProductTask) -> ProductResult<ProductTask>;
    fn update_task(&self, task: ProductTask) -> ProductResult<ProductTask>;
    fn delete_task(&self, task_id: &TaskId) -> ProductResult<()>;
    fn update_task_dependencies(
        &self,
        task_id: &TaskId,
        depends_on: Vec<TaskId>,
        expected: ExpectedRevision,
    ) -> ProductResult<ProductTask>;
    fn get_project(&self, project_id: &ProjectId) -> ProductResult<Project>;
    fn ensure_default_workspace_project(
        &self,
        workspace_path: Option<&str>,
    ) -> ProductResult<Project>;
    fn list_projects(&self) -> ProductResult<Vec<Project>>;
    fn get_task(&self, task_id: &TaskId) -> ProductResult<ProductTask>;
    fn list_tasks(&self) -> ProductResult<Vec<ProductTask>>;
    fn accept_task_handoff(
        &self,
        import: ProductTaskHandoffImport,
    ) -> ProductResult<ProductTaskHandoffRecord>;
    fn task_handoff_for_task(
        &self,
        task_id: &TaskId,
    ) -> ProductResult<Option<ProductTaskHandoffRecord>>;
    fn record_binding(&self, binding: AgentSessionBinding) -> ProductResult<AgentSessionBinding>;
    fn list_bindings_for_task(&self, task_id: &TaskId) -> ProductResult<Vec<AgentSessionBinding>>;
    fn find_task_id_by_session(&self, session_id: &str) -> ProductResult<Option<TaskId>>;
    fn replace_binding_for_task(
        &self,
        binding: AgentSessionBinding,
    ) -> ProductResult<AgentSessionBinding>;
    /// Drop product Agent session bindings for a task (e.g. user session reset).
    fn clear_bindings_for_task(&self, task_id: &TaskId) -> ProductResult<usize>;
    /// Lists imported legacy messages bound to `task_id` in chronological order.
    fn list_legacy_messages_for_task(
        &self,
        _task_id: &TaskId,
    ) -> ProductResult<Vec<crate::LegacyImportedMessage>> {
        Ok(Vec::new())
    }
}
