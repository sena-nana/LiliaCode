//! The product rules of LiliaCode and the only way to change product data under them.
//!
//! A caller hands [`ProductService::execute`] a [`ProductCommand`], which says what to do and not
//! what to store. The rules, the change, its event and the stored result share one transaction.
//! Whoever follows the changes reads the events through a [`Subscription`] and the data itself.

mod command;
mod conversation;
mod milestone;
mod notify;
mod outcome;
mod overview;
mod query;
mod service;
mod task;
mod text;
pub mod workflow;

pub use command::{
    ConversationChange, MilestoneChange, MilestonePatch, NewMilestone, NewTask, ProductCommand,
    TaskChange, TaskPatch,
};
pub use conversation::{LABEL_MAX_CHARS, clean_label, same_label, sort_labels};
pub use milestone::{
    MilestoneOverview, MilestoneProgress, TaskCounts, accepts_tasks, allowed_milestone_statuses,
    milestone_overview, milestone_progress, milestone_prompt, tasks_to_add,
};
pub use notify::{News, Subscription};
pub use outcome::{CommandError, CommandOutcome, CommandResult, CommandValue, TaskName};
pub use overview::{
    Attention, AttentionReason, AttentionSubject, ProjectOverview, RunFailure, StatusCounts,
    project_overview,
};
pub use query::{Readiness, readiness, waiting_tasks};
pub use service::{ProductService, role_agents};
pub use task::allowed_statuses;
pub use text::{show_hidden_characters, visible_block, visible_excerpt, visible_line};
