use lilia_contracts::{
    ProductConversation, ProductEntity, ProductEntityKind, ProductError, ProductEvent,
    ProductMemory, ProductMilestone, ProductTask, ProjectAsset, TaskId,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type CommandResult = Result<CommandOutcome, CommandError>;

#[derive(Clone, Debug, PartialEq)]
pub struct CommandOutcome {
    pub value: CommandValue,
    /// One for each entity whose revision rose, that is gone, whose readiness was seen or that got a
    /// note, the one the command names first.
    /// Empty if everything already was as the command wants it.
    pub events: Vec<ProductEvent>,
    /// The command ran before under this key. `value` is what it left then, not the current state.
    pub duplicate: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandValue {
    Entity(Box<ProductEntity>),
    Entities(Vec<ProductEntity>),
    Deleted {
        kind: ProductEntityKind,
        id: String,
    },
    /// What [`crate::ProductCommand::UndoMemoryMerge`] left.
    MergeUndone {
        kept: Box<ProductEntity>,
        /// Without those that were deleted, or taken out of the archive by hand, since the merge.
        restored: Vec<ProductEntity>,
        /// The content of `kept` was not changed since the merge and is as before it.
        content_restored: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Error)]
pub enum CommandError {
    /// The entity changed since the caller read it. Nothing was written.
    #[error(
        "{} `{}` is at revision {} by now",
        current.kind().as_str(), current.id(), current.revision().get()
    )]
    Stale { current: Box<ProductEntity> },
    /// Each task depends on the next one and the last one on the first.
    #[error("the dependencies would form a cycle: {}", describe_cycle(tasks))]
    DependencyCycle { tasks: Vec<TaskName> },
    /// These tasks of the milestone are neither done nor cancelled.
    #[error("the milestone still has {} unfinished tasks", tasks.len())]
    UnfinishedTasks { tasks: Vec<TaskName> },
    /// The milestone or its tasks changed since the author of the note read them. Nothing was
    /// written.
    #[error("the milestone or its tasks were changed since they were read")]
    NoteOutdated,
    #[error(transparent)]
    Product(#[from] ProductError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskName {
    pub id: TaskId,
    pub title: String,
}

impl CommandOutcome {
    /// The task as the command left it, if it was about a task that still exists.
    pub fn task(&self) -> Option<&ProductTask> {
        match &self.value {
            CommandValue::Entity(entity) => as_task(entity),
            _ => None,
        }
    }

    /// The tasks that [`crate::ProductCommand::CreateTasks`] made, in the order of the command.
    pub fn tasks(&self) -> Vec<&ProductTask> {
        match &self.value {
            CommandValue::Entities(entities) => entities.iter().filter_map(as_task).collect(),
            _ => Vec::new(),
        }
    }

    /// The milestone as the command left it, if it was about a milestone that still exists.
    pub fn milestone(&self) -> Option<&ProductMilestone> {
        match &self.value {
            CommandValue::Entity(entity) => as_milestone(entity),
            _ => None,
        }
    }

    /// The asset as the command left it, if it was about an asset that still exists.
    pub fn asset(&self) -> Option<&ProjectAsset> {
        match &self.value {
            CommandValue::Entity(entity) => as_asset(entity),
            _ => None,
        }
    }

    /// The memory as the command left it, if it was about a memory that still exists. Of a merge it
    /// is the one that stays.
    pub fn memory(&self) -> Option<&ProductMemory> {
        match &self.value {
            CommandValue::Entity(entity) | CommandValue::MergeUndone { kept: entity, .. } => {
                as_memory(entity)
            }
            _ => None,
        }
    }

    /// The conversation as the command left it, if it was about one.
    pub fn conversation(&self) -> Option<&ProductConversation> {
        match &self.value {
            CommandValue::Entity(entity) => match &**entity {
                ProductEntity::Conversation(conversation) => Some(conversation),
                _ => None,
            },
            _ => None,
        }
    }
}

impl CommandError {
    /// The task as it is now, if that is what made the command stale.
    pub fn current_task(&self) -> Option<&ProductTask> {
        match self {
            Self::Stale { current } => as_task(current),
            _ => None,
        }
    }

    /// The milestone as it is now, if that is what made the command stale.
    pub fn current_milestone(&self) -> Option<&ProductMilestone> {
        match self {
            Self::Stale { current } => as_milestone(current),
            _ => None,
        }
    }

    /// The asset as it is now, if that is what made the command stale.
    pub fn current_asset(&self) -> Option<&ProjectAsset> {
        match self {
            Self::Stale { current } => as_asset(current),
            _ => None,
        }
    }

    /// The memory as it is now, if that is what made the command stale.
    pub fn current_memory(&self) -> Option<&ProductMemory> {
        match self {
            Self::Stale { current } => as_memory(current),
            _ => None,
        }
    }
}

fn as_memory(entity: &ProductEntity) -> Option<&ProductMemory> {
    match entity {
        ProductEntity::Memory(memory) => Some(memory),
        _ => None,
    }
}

fn as_asset(entity: &ProductEntity) -> Option<&ProjectAsset> {
    match entity {
        ProductEntity::ProjectAsset(asset) => Some(asset),
        _ => None,
    }
}

fn as_milestone(entity: &ProductEntity) -> Option<&ProductMilestone> {
    match entity {
        ProductEntity::Milestone(milestone) => Some(milestone),
        _ => None,
    }
}

fn as_task(entity: &ProductEntity) -> Option<&ProductTask> {
    match entity {
        ProductEntity::Task(task) => Some(task),
        _ => None,
    }
}

fn describe_cycle(tasks: &[TaskName]) -> String {
    let titles: Vec<&str> = tasks
        .iter()
        .chain(tasks.first())
        .map(|task| task.title.as_str())
        .collect();
    titles.join(" → ")
}
