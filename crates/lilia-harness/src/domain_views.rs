use lilia_contracts::{
    ArtifactMaterializationStatus, ProductEntity, ProductEntityKind, ProductMilestoneStatus,
    ProductWorkflowStatus,
};
use lilia_storage::ProductRepository;
use serde::{Deserialize, Serialize};

use crate::HarnessError;
use crate::memory_service::MemoryService;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainItemSummary {
    pub id: String,
    pub title: String,
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainSummary {
    pub memory_count: usize,
    pub milestone_count: usize,
    pub workflow_count: usize,
    pub asset_count: usize,
    pub memories: Vec<DomainItemSummary>,
    pub milestones: Vec<DomainItemSummary>,
    pub workflows: Vec<DomainItemSummary>,
}

/// Reads persisted domain entities from `product.db` via [`ProductRepository::list_entities`].
pub fn read_domain_summary(repo: &dyn ProductRepository) -> Result<DomainSummary, HarnessError> {
    read_domain_summary_with_memories(repo, None)
}

/// Reads persisted domain entities from `product.db` and memories from `product_memories` via
/// [`MemoryService`] when supplied.
pub fn read_domain_summary_with_memories(
    repo: &dyn ProductRepository,
    memory_service: Option<&MemoryService>,
) -> Result<DomainSummary, HarnessError> {
    let milestones = repo
        .list_entities(ProductEntityKind::Milestone)?
        .into_iter()
        .filter_map(|entity| match entity {
            ProductEntity::Milestone(m) => Some(DomainItemSummary {
                id: m.id.as_str().to_owned(),
                title: m.title,
                status: milestone_status_label(m.status).to_owned(),
            }),
            _ => None,
        })
        .collect::<Vec<_>>();

    let workflows = repo
        .list_entities(ProductEntityKind::Workflow)?
        .into_iter()
        .filter_map(|entity| match entity {
            ProductEntity::Workflow(w) => Some(DomainItemSummary {
                id: w.id.as_str().to_owned(),
                title: w.name,
                status: workflow_status_label(w.status).to_owned(),
            }),
            _ => None,
        })
        .collect::<Vec<_>>();

    let asset_count = repo
        .list_entities(ProductEntityKind::ProjectAsset)?
        .into_iter()
        .filter(|entity| matches!(entity, ProductEntity::ProjectAsset(_)))
        .count();

    let mut memories = Vec::new();
    let mut seen_memory_ids = std::collections::HashSet::new();
    if let Some(svc) = memory_service {
        for mem in svc.list_memories(None, None)? {
            if seen_memory_ids.insert(mem.id.clone()) {
                memories.push(DomainItemSummary {
                    id: mem.id,
                    title: mem.title,
                    status: mem.scope.as_str().to_owned(),
                });
            }
        }
    }
    for entity in repo.list_entities(ProductEntityKind::Artifact)? {
        if let ProductEntity::Artifact(artifact) = entity
            && (artifact
                .provenance
                .as_deref()
                .is_some_and(is_memory_provenance)
                || artifact.artifact_ref.starts_with("memory:"))
        {
            let id = artifact.id.as_str().to_owned();
            if seen_memory_ids.insert(id.clone()) {
                memories.push(DomainItemSummary {
                    id,
                    title: artifact.artifact_ref,
                    status: artifact_status_label(artifact.materialization).to_owned(),
                });
            }
        }
    }

    Ok(DomainSummary {
        memory_count: memories.len(),
        milestone_count: milestones.len(),
        workflow_count: workflows.len(),
        asset_count,
        memories,
        milestones,
        workflows,
    })
}

fn is_memory_provenance(provenance: &str) -> bool {
    let lower = provenance.trim().to_ascii_lowercase();
    lower == "memory" || lower.starts_with("memory.") || lower.starts_with("memory:")
}

const fn milestone_status_label(status: ProductMilestoneStatus) -> &'static str {
    match status {
        ProductMilestoneStatus::Planned => "planned",
        ProductMilestoneStatus::Active => "active",
        ProductMilestoneStatus::Completed => "completed",
        ProductMilestoneStatus::Cancelled => "cancelled",
    }
}

const fn workflow_status_label(status: ProductWorkflowStatus) -> &'static str {
    match status {
        ProductWorkflowStatus::Draft => "draft",
        ProductWorkflowStatus::Published => "published",
        ProductWorkflowStatus::Disabled => "disabled",
    }
}

const fn artifact_status_label(status: ArtifactMaterializationStatus) -> &'static str {
    match status {
        ArtifactMaterializationStatus::Referenced => "referenced",
        ArtifactMaterializationStatus::Materialized => "materialized",
        ArtifactMaterializationStatus::Missing => "missing",
        ArtifactMaterializationStatus::Archived => "archived",
    }
}

#[cfg(test)]
mod tests {
    use lilia_contracts::{
        Actor, AgentSessionRef, ArtifactId, AssetContent, AssetUsage, AssetVersion, ConversationId,
        DesignPrinciple, MilestoneId, ProductArtifact, ProductMilestone, ProductRevision,
        ProductWorkflow, ProjectAsset, ProjectAssetId, ProjectId, WorkflowId,
    };
    use lilia_storage::SqliteProductStore;

    use super::*;

    #[test]
    fn domain_summary_reads_persisted_milestones_workflows_assets_and_memories() {
        let store = SqliteProductStore::open_in_memory().expect("open store");
        let empty = read_domain_summary(&store).expect("empty summary");
        assert_eq!(empty, DomainSummary::default());

        let project_id = ProjectId::new("proj-1").unwrap();
        store
            .create_project(lilia_contracts::Project::new(project_id.clone(), "Demo").unwrap())
            .unwrap();
        // Nothing in the program creates these yet.
        let insert = |entity: ProductEntity| {
            store
                .db()
                .lock()
                .execute(
                    "INSERT INTO product_entities(kind, id, payload_json, revision)
                     VALUES (?1, ?2, ?3, 1)",
                    rusqlite::params![
                        entity.kind().as_str(),
                        entity.id(),
                        serde_json::to_string(&entity).unwrap()
                    ],
                )
                .unwrap();
        };

        insert(ProductEntity::Milestone(
            ProductMilestone::new(MilestoneId::new("ms-1").unwrap(), project_id.clone(), "M3")
                .unwrap(),
        ));

        let mut workflow =
            ProductWorkflow::new(WorkflowId::new("wf-1").unwrap(), "Review").unwrap();
        workflow.publish();
        store.create_workflow(workflow).unwrap();

        let asset = ProjectAsset {
            id: ProjectAssetId::new("asset-1").unwrap(),
            project_id,
            usage: AssetUsage::Always,
            sort_order: 0,
            current: AssetVersion {
                number: 1,
                content: AssetContent::DesignPrinciple(DesignPrinciple {
                    title: "Harness".into(),
                    text: "One way in".into(),
                    ..Default::default()
                }),
                author: Actor::User,
                created_at: 1,
                restored_from: None,
            },
            revision: ProductRevision::INITIAL,
        };
        store.transact(|tx| tx.insert_asset(&asset)).unwrap();

        let mut memory_artifact = ProductArtifact::new(
            ArtifactId::new("mem-1").unwrap(),
            ConversationId::new("conv-1").unwrap(),
            AgentSessionRef::new("sess-1").unwrap(),
            "memory:cargo-first",
            "text/plain",
        )
        .unwrap();
        memory_artifact.provenance = Some("memory".into());
        insert(ProductEntity::Artifact(memory_artifact));

        let summary = read_domain_summary(&store).expect("populated summary");
        assert_eq!(summary.milestone_count, 1);
        assert_eq!(summary.workflow_count, 1);
        assert_eq!(summary.asset_count, 1);
        assert_eq!(summary.memory_count, 1);
        assert_eq!(summary.milestones[0].title, "M3");
        assert_eq!(summary.milestones[0].status, "planned");
        assert_eq!(summary.workflows[0].title, "Review");
        assert_eq!(summary.workflows[0].status, "published");
        assert_eq!(summary.memories[0].title, "memory:cargo-first");
    }
}
