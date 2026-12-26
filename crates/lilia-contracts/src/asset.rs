use serde::{Deserialize, Serialize};

use crate::{Actor, ProductRevision, ProjectAssetId, ProjectId};

/// Something written down about a project that keeps all its versions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAsset {
    pub id: ProjectAssetId,
    pub project_id: ProjectId,
    pub usage: AssetUsage,
    pub sort_order: i64,
    /// The newest version, which is the one in force.
    pub current: AssetVersion,
    pub revision: ProductRevision,
}

/// When the agent is given the asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetUsage {
    Always,
    /// In conversations of a task that names it, see [`crate::ProductTask::principle_ids`].
    WithTask,
    Disabled,
}

/// Never changed once it is written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetVersion {
    /// Counts up from 1.
    pub number: u32,
    pub content: AssetContent,
    pub author: Actor,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    /// The version whose content this one brought back.
    pub restored_from: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum AssetContent {
    DesignPrinciple(DesignPrinciple),
}

/// How the user wants the project to be designed. Only the title and the text are required, the
/// other fields may be empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesignPrinciple {
    pub title: String,
    pub text: String,
    /// What it applies to.
    pub scope: String,
    pub examples: String,
    pub counterexamples: String,
}

impl AssetContent {
    pub fn title(&self) -> &str {
        match self {
            Self::DesignPrinciple(principle) => &principle.title,
        }
    }
}

impl ProjectAsset {
    pub fn title(&self) -> &str {
        self.current.content.title()
    }
}
