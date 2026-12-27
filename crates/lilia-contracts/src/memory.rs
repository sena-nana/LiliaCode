use serde::{Deserialize, Serialize};

use crate::{ConversationId, MemoryId, ProductRevision, ProjectId};

/// Something the agent is told in later conversations. It keeps all its versions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductMemory {
    pub id: MemoryId,
    pub scope: MemoryScope,
    /// The project may be gone: homes of older versions kept the memories of deleted projects.
    pub project_id: Option<ProjectId>,
    pub conversation_id: Option<ConversationId>,
    /// What the version [`Self::version`] says.
    pub content: MemoryContent,
    pub version: u32,
    /// Who wrote the first version.
    pub origin: MemoryAuthor,
    pub state: MemoryState,
    /// Given to the agent with every message instead of only with those it is relevant to.
    pub always: bool,
    pub feedback: MemoryFeedback,
    /// The memory that took in the content of this one.
    pub merged_into: Option<MemoryId>,
    /// Memories that the user said are no duplicates of this one.
    pub kept_apart: Vec<MemoryId>,
    /// How often it was given to the agent with a message since `counted_since`.
    pub provided_count: u64,
    pub last_provided_at: Option<i64>,
    pub counted_since: i64,
    /// When the user last decided to keep it although it was not used.
    pub kept_at: Option<i64>,
    pub created_at: i64,
    /// When the content or the place last changed.
    pub updated_at: i64,
    pub revision: ProductRevision,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryContent {
    pub title: String,
    pub text: String,
    pub tags: Vec<String>,
}

/// Never changed once it is written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryVersion {
    /// Counts up from 1.
    pub number: u32,
    pub content: MemoryContent,
    pub author: MemoryAuthor,
    /// The conversation it was written in, if that is known.
    pub conversation_id: Option<ConversationId>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    /// The version whose content this one brought back.
    pub restored_from: Option<u32>,
    /// The memories that a merge archived when it wrote this version.
    pub merged: Vec<MergedMemory>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedMemory {
    pub id: MemoryId,
    /// What the merge replaced with [`MemoryState::Archived`].
    pub state: MemoryState,
    /// Where it applied. The project can be deleted before the merge is undone.
    pub project_id: Option<ProjectId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    #[default]
    Global,
    Project,
    /// Written as "task" before conversations and tasks were separate.
    #[serde(alias = "task")]
    Conversation,
}

/// Only an active memory is given to the agent or found by it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryState {
    #[default]
    Active,
    Disabled,
    Archived,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryFeedback {
    #[default]
    None,
    Useful,
    Useless,
}

/// Until version 13 of the product database, what an agent saved with a tool counted as `Manual`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAuthor {
    #[default]
    Manual,
    Agent,
    AutoExtracted,
    Imported,
}

impl MemoryScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Conversation => "conversation",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project" => Self::Project,
            "conversation" | "task" => Self::Conversation,
            _ => Self::Global,
        }
    }
}

impl MemoryState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
            Self::Archived => "archived",
        }
    }

    /// One that is not known gives the agent nothing.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "active" => Self::Active,
            "archived" => Self::Archived,
            _ => Self::Disabled,
        }
    }
}

impl MemoryFeedback {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Useful => "useful",
            Self::Useless => "useless",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "useful" => Self::Useful,
            "useless" => Self::Useless,
            _ => Self::None,
        }
    }
}

impl MemoryAuthor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Agent => "agent",
            Self::AutoExtracted => "auto_extracted",
            Self::Imported => "imported",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agent" => Self::Agent,
            "auto_extracted" | "auto" => Self::AutoExtracted,
            "imported" => Self::Imported,
            _ => Self::Manual,
        }
    }
}
