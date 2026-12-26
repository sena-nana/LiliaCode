use serde::{Deserialize, Serialize};

use crate::{Actor, ProductRevision, ProjectAssetId, ProjectId};

/// Something written down about a project that keeps all its versions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAsset {
    pub id: ProjectAssetId,
    pub project_id: ProjectId,
    /// Always [`AssetUsage::Disabled`] for a diagram, which the agent only reads when it asks.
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
    Diagram(Diagram),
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

/// The parts of a project and how they are connected. Where they are drawn is not stored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagram {
    pub title: String,
    pub note: String,
    pub nodes: Vec<DiagramNode>,
    pub edges: Vec<DiagramEdge>,
    /// The Git commit of the project when this was written. `None` without a repository.
    pub commit: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramNode {
    /// Unique in the diagram and the same in all versions.
    pub id: String,
    /// Unique in the diagram as well.
    pub name: String,
    pub note: String,
    /// Where in the project it is.
    pub path: String,
}

/// There is at most one from a node to another.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramEdge {
    /// The id of a node, as is `to`.
    pub from: String,
    pub to: String,
    pub note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AssetKind {
    Principle,
    Diagram,
}

impl AssetContent {
    pub fn kind(&self) -> AssetKind {
        match self {
            Self::DesignPrinciple(_) => AssetKind::Principle,
            Self::Diagram(_) => AssetKind::Diagram,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::DesignPrinciple(principle) => &principle.title,
            Self::Diagram(diagram) => &diagram.title,
        }
    }

    pub fn as_principle(&self) -> Option<&DesignPrinciple> {
        match self {
            Self::DesignPrinciple(principle) => Some(principle),
            Self::Diagram(_) => None,
        }
    }

    pub fn as_diagram(&self) -> Option<&Diagram> {
        match self {
            Self::Diagram(diagram) => Some(diagram),
            Self::DesignPrinciple(_) => None,
        }
    }

    /// Whether both say the same, whenever it was written.
    pub fn says_the_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Diagram(one), Self::Diagram(other)) => {
                (&one.title, &one.note, &one.nodes, &one.edges)
                    == (&other.title, &other.note, &other.nodes, &other.edges)
            }
            _ => self == other,
        }
    }
}

impl Diagram {
    pub fn node(&self, id: &str) -> Option<&DiagramNode> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// How many edges begin or end at the node.
    pub fn edges_at(&self, id: &str) -> usize {
        self.edges.iter().filter(|edge| edge.touches(id)).count()
    }
}

impl DiagramEdge {
    pub fn touches(&self, id: &str) -> bool {
        self.from == id || self.to == id
    }

    pub fn joins(&self, other: &Self) -> bool {
        (&self.from, &self.to) == (&other.from, &other.to)
    }
}

impl ProjectAsset {
    pub fn title(&self) -> &str {
        self.current.content.title()
    }
}
