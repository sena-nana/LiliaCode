use serde::{Deserialize, Serialize};

use crate::{AgentSessionRef, ArtifactId, ConversationId, ProductRevision};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactMaterializationStatus {
    Referenced,
    Materialized,
    Missing,
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRetention {
    Session,
    Task,
    Project,
    Permanent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductArtifact {
    pub id: ArtifactId,
    pub conversation_id: ConversationId,
    pub agent_session: AgentSessionRef,
    pub source_event_id: Option<String>,
    pub artifact_ref: String,
    /// Content identity for deduplicating materialized artifacts.
    #[serde(default)]
    pub content_hash: Option<String>,
    pub resource_ref: Option<String>,
    pub media_type: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    pub materialization: ArtifactMaterializationStatus,
    pub retention: ArtifactRetention,
    pub provenance: Option<String>,
    pub revision: ProductRevision,
}

impl ProductArtifact {
    pub fn new(
        id: ArtifactId,
        conversation_id: ConversationId,
        agent_session: AgentSessionRef,
        artifact_ref: impl Into<String>,
        media_type: impl Into<String>,
    ) -> Result<Self, crate::ProductError> {
        let artifact_ref = artifact_ref.into();
        let media_type = media_type.into();
        if artifact_ref.trim().is_empty() {
            return Err(crate::ProductError::InvalidInput {
                field: "artifact_ref".into(),
                message: "artifact_ref must not be empty".into(),
            });
        }
        if media_type.trim().is_empty() {
            return Err(crate::ProductError::InvalidInput {
                field: "media_type".into(),
                message: "media_type must not be empty".into(),
            });
        }
        Ok(Self {
            id,
            conversation_id,
            agent_session,
            source_event_id: None,
            artifact_ref,
            content_hash: None,
            resource_ref: None,
            media_type,
            size_bytes: None,
            materialization: ArtifactMaterializationStatus::Referenced,
            retention: ArtifactRetention::Session,
            provenance: None,
            revision: ProductRevision::INITIAL,
        })
    }

    pub fn set_materialization(
        &mut self,
        status: ArtifactMaterializationStatus,
        resource_ref: Option<String>,
    ) -> Result<bool, crate::ProductError> {
        if status == ArtifactMaterializationStatus::Materialized
            && resource_ref.as_deref().is_none_or(str::is_empty)
        {
            return Err(crate::ProductError::InvalidInput {
                field: "resource_ref".into(),
                message: "materialized artifact requires resource_ref".into(),
            });
        }
        if self.materialization == status && self.resource_ref == resource_ref {
            return Ok(false);
        }
        self.materialization = status;
        self.resource_ref = resource_ref;
        self.revision = self.revision.next();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn materialized_artifact_requires_resource_reference() {
        let mut artifact = ProductArtifact::new(
            ArtifactId::new("artifact-1").unwrap(),
            ConversationId::new("conversation-1").unwrap(),
            AgentSessionRef::new("session-1").unwrap(),
            "agent-artifact-1",
            "text/plain",
        )
        .unwrap();
        assert!(matches!(
            artifact.set_materialization(ArtifactMaterializationStatus::Materialized, None),
            Err(crate::ProductError::InvalidInput { .. })
        ));
        assert!(
            artifact
                .set_materialization(
                    ArtifactMaterializationStatus::Materialized,
                    Some("resource://artifact-1".into())
                )
                .unwrap()
        );
    }

    #[test]
    fn browser_artifact_optional_fields_are_backward_compatible() {
        let artifact: ProductArtifact = serde_json::from_value(json!({
            "id": "artifact-legacy",
            "conversationId": "conversation-legacy",
            "agentSession": "session-legacy",
            "sourceEventId": null,
            "artifactRef": "legacy",
            "resourceRef": null,
            "mediaType": "image/png",
            "materialization": "referenced",
            "retention": "session",
            "provenance": null,
            "revision": 1
        }))
        .unwrap();
        assert_eq!(artifact.content_hash, None);
        assert_eq!(artifact.size_bytes, None);
        let encoded = serde_json::to_value(&artifact).unwrap();
        assert!(encoded.get("contentHash").is_some());
        assert!(encoded.get("sizeBytes").is_some());
    }
}
