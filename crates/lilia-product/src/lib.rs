//! The product rules of LiliaCode and the only way to change product data under them.
//!
//! A caller hands [`ProductService::execute`] a [`ProductCommand`], which says what to do and not
//! what to store. The rules, the change, its event and the stored result share one transaction.
//! Whoever follows the changes reads the events through a [`Subscription`] and the data itself.

mod asset;
mod command;
mod conversation;
mod diagram;
mod memory;
mod milestone;
mod notify;
mod outcome;
mod overview;
mod query;
mod service;
mod task;
mod text;
pub mod workflow;

pub use asset::{
    ASSET_TITLE_MAX_CHARS, AssetField, AssetFieldChange, AssetVersions, PRINCIPLE_MAX_CHARS,
    asset_changes, principle_chars,
};
pub use command::{
    AssetChange, AssetPatch, ConversationChange, MemoryChange, MemoryMerge, MemoryPatch,
    MemoryPlace, MilestoneChange, MilestonePatch, NewAsset, NewMemory, NewMilestone,
    NewMilestoneNote, NewTask, ProductCommand, TaskChange, TaskPatch,
};
pub use conversation::{LABEL_MAX_CHARS, clean_label, same_label, sort_labels};
pub use diagram::{
    DIAGRAM_MAX_CHARS, DIAGRAM_MAX_EDGES, DIAGRAM_MAX_NODES, DIAGRAM_NODE_ID_MAX_CHARS,
    DIAGRAM_NODE_NAME_MAX_CHARS, diagram_chars, diagram_prompt, edge_name,
};
pub use memory::{
    MEMORIES_COMPARED, MEMORIES_PER_MESSAGE, MEMORY_MAX_CHARS, MEMORY_TITLE_MAX_CHARS,
    MEMORY_UNUSED_DAYS, MemoryLikeness, MemoryPair, MemoryPairs, MemoryVersions, are_kept_apart,
    is_memory_unused, memory_likeness, memory_pairs, memory_use_unknown_since, memory_words,
    topic_words,
};
pub use milestone::{
    MILESTONE_NOTE_MAX_CHARS, MILESTONE_NOTE_SAVED, MilestoneOverview, MilestoneProgress,
    NoteState, TaskCounts, accepts_tasks, allowed_milestone_statuses, milestone_note_prompt,
    milestone_overview, milestone_progress, milestone_prompt, note_basis, note_state, tasks_to_add,
};
pub use notify::{News, Subscription};
pub use outcome::{CommandError, CommandOutcome, CommandResult, CommandValue, TaskName};
pub use overview::{
    Attention, AttentionReason, AttentionSubject, ProjectOverview, RunFailure, StatusCounts,
    project_overview,
};
pub use query::{Readiness, readiness, waiting_tasks};
pub use service::{ProductService, role_agents};
pub use task::{NEW_TASKS_MAX, NEW_TASKS_MAX_CHARS, allowed_statuses};
pub use text::{show_hidden_characters, visible_block, visible_excerpt, visible_line};
