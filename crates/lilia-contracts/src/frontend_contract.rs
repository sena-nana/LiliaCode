use std::sync::OnceLock;

use serde::Deserialize;

/// Frontend and non-Rust clients consume this checked-in authority manifest.
pub const PRODUCT_CORE_FRONTEND_CONTRACT_JSON: &str =
    include_str!("../contracts/product-core-contract.json");

#[derive(Deserialize)]
struct FrontendContract {
    events: FrontendEvents,
}

#[derive(Deserialize)]
struct FrontendEvents {
    product: String,
}

pub fn product_event_name() -> &'static str {
    static CONTRACT: OnceLock<FrontendContract> = OnceLock::new();
    &CONTRACT
        .get_or_init(|| {
            serde_json::from_str(PRODUCT_CORE_FRONTEND_CONTRACT_JSON)
                .expect("product-core-contract.json must be valid")
        })
        .events
        .product
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    use crate::{
        Actor, AgentSessionBinding, AgentSessionRef, ArtifactId, AssetContent, AssetUsage,
        AssetVersion, AssignmentId, BindingId, ConversationId, DesignPrinciple, MemoryAuthor,
        MemoryContent, MemoryFeedback, MemoryId, MemoryScope, MemoryState, MilestoneId,
        ProductArtifact, ProductAssignment, ProductConversation, ProductEntity, ProductEntityKind,
        ProductMemory, ProductMilestone, ProductRevision, ProductTask, ProductWorkflow, Project,
        ProjectAsset, ProjectAssetId, ProjectId, TaskId, WorkflowId, WorkflowRunId,
    };

    use super::PRODUCT_CORE_FRONTEND_CONTRACT_JSON;

    #[test]
    fn frontend_manifest_matches_serialized_rust_product_entities() {
        let manifest: Value = serde_json::from_str(PRODUCT_CORE_FRONTEND_CONTRACT_JSON).unwrap();
        let manifest_kinds = manifest["entityKinds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            manifest_kinds,
            ProductEntityKind::ALL
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>()
        );

        for entity in fixtures() {
            let serialized = serde_json::to_value(&entity).unwrap();
            let kind = serialized["kind"].as_str().unwrap();
            let rust_fields = serialized["value"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>();
            let manifest_fields = manifest["fields"][kind]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap())
                .collect::<BTreeSet<_>>();
            assert_eq!(manifest_fields, rust_fields, "contract drift for {kind}");
        }
    }

    fn fixtures() -> Vec<ProductEntity> {
        let project_id = ProjectId::new("project-1").unwrap();
        let task_id = TaskId::new("task-1").unwrap();
        let conversation_id = ConversationId::new("conversation-1").unwrap();
        let mut workflow =
            ProductWorkflow::new(WorkflowId::new("workflow-1").unwrap(), "Workflow").unwrap();
        workflow.publish();
        let mut conversation =
            ProductConversation::new(conversation_id.clone(), project_id.clone(), "Conversation")
                .unwrap();
        conversation.interrupted_at = Some(1);
        conversation.workflow_run_id = Some(WorkflowRunId::new("run-1").unwrap());
        vec![
            ProductEntity::Project(Project::new(project_id.clone(), "Project").unwrap()),
            ProductEntity::Task(
                ProductTask::new(task_id.clone(), project_id.clone(), "Task").unwrap(),
            ),
            ProductEntity::Conversation(conversation),
            ProductEntity::Milestone(
                ProductMilestone::new(
                    MilestoneId::new("milestone-1").unwrap(),
                    project_id.clone(),
                    "Milestone",
                )
                .unwrap(),
            ),
            ProductEntity::Binding(AgentSessionBinding {
                binding_id: BindingId::new("binding-1").unwrap(),
                conversation_id: conversation_id.clone(),
                agent_session: AgentSessionRef::new("session-1").unwrap(),
                profile_id: None,
                revision: ProductRevision::INITIAL,
            }),
            ProductEntity::Workflow(workflow),
            ProductEntity::Assignment(
                ProductAssignment::new(
                    AssignmentId::new("assignment-1").unwrap(),
                    task_id,
                    "reviewer",
                    "user-1",
                )
                .unwrap(),
            ),
            ProductEntity::Artifact(
                ProductArtifact::new(
                    ArtifactId::new("artifact-1").unwrap(),
                    conversation_id,
                    AgentSessionRef::new("session-1").unwrap(),
                    "artifact-ref-1",
                    "text/plain",
                )
                .unwrap(),
            ),
            ProductEntity::ProjectAsset(ProjectAsset {
                id: ProjectAssetId::new("asset-1").unwrap(),
                project_id,
                usage: AssetUsage::Always,
                sort_order: 0,
                current: AssetVersion {
                    number: 1,
                    content: AssetContent::DesignPrinciple(DesignPrinciple::default()),
                    author: Actor::User,
                    created_at: 1,
                    restored_from: None,
                },
                revision: ProductRevision::INITIAL,
            }),
            ProductEntity::Memory(ProductMemory {
                id: MemoryId::new("memory-1").unwrap(),
                scope: MemoryScope::Global,
                project_id: None,
                conversation_id: None,
                content: MemoryContent::default(),
                version: 1,
                origin: MemoryAuthor::Manual,
                state: MemoryState::Active,
                always: true,
                feedback: MemoryFeedback::None,
                merged_into: None,
                kept_apart: Vec::new(),
                provided_count: 0,
                last_provided_at: None,
                counted_since: 1,
                kept_at: None,
                created_at: 1,
                updated_at: 1,
                revision: ProductRevision::INITIAL,
            }),
        ]
    }
}
