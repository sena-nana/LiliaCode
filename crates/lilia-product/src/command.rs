use lilia_contracts::{
    AssetContent, AssetUsage, ConversationId, ExpectedRevision, LocalDate, MemoryContent,
    MemoryFeedback, MemoryId, MemoryState, MilestoneId, ProductMilestoneStatus, ProductRole,
    ProductTaskPriority, ProductTaskStatus, ProjectAssetId, ProjectId, TaskId,
};
use serde::Serialize;

/// What someone wants to change. Who wants it is in [`lilia_contracts::ProductCommandMeta`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductCommand {
    /// Takes no expected revision.
    CreateTask(NewTask),
    /// All of them in this order or none. Takes no expected revision. See [`crate::NEW_TASKS_MAX`]
    /// and [`crate::NEW_TASKS_MAX_CHARS`].
    CreateTasks(Vec<NewTask>),
    ChangeTask {
        id: TaskId,
        change: TaskChange,
    },
    /// Takes no expected revision. The new milestone is the last one of its project.
    CreateMilestone(NewMilestone),
    ChangeMilestone {
        id: MilestoneId,
        change: MilestoneChange,
    },
    /// Takes the place of the note the milestone has and leaves the milestone as it is. Takes no
    /// expected revision, see [`NewMilestoneNote::basis`].
    SaveMilestoneNote(NewMilestoneNote),
    /// Takes no expected revision. The new asset is the last one of its project.
    CreateAsset(NewAsset),
    ChangeAsset {
        id: ProjectAssetId,
        change: AssetChange,
    },
    /// Takes no expected revision. Changes nothing and returns the memory that is there if it is
    /// not from the user and one in the same place, in whatever state, says the same.
    CreateMemory(NewMemory),
    /// Only for the user, as are all commands on memories that exist.
    ChangeMemory {
        id: MemoryId,
        change: MemoryChange,
    },
    /// Expects the revision of the memory that stays.
    MergeMemories(MemoryMerge),
    /// Undoes the merge that wrote `version` of the memory `id`: what it archived is as before, and
    /// so is the content, unless that was changed since. See
    /// [`crate::CommandValue::MergeUndone`]. Takes no expected revision.
    UndoMemoryMerge {
        id: MemoryId,
        version: u32,
    },
    ChangeConversation {
        id: ConversationId,
        change: ConversationChange,
    },
}

impl ProductCommand {
    /// Tells whether it is the same command. It is that too when it runs again after a commit.
    pub(crate) fn without_commit(&self) -> Self {
        let mut command = self.clone();
        let content = match &mut command {
            Self::CreateAsset(new) => Some(&mut new.content),
            Self::ChangeAsset {
                change: AssetChange::Edit(patch),
                ..
            } => patch.content.as_mut(),
            _ => None,
        };
        if let Some(AssetContent::Diagram(diagram)) = content {
            diagram.commit = None;
        }
        command
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewTask {
    pub project_id: ProjectId,
    pub title: String,
    pub description: Option<String>,
    pub priority: ProductTaskPriority,
    pub tags: Vec<String>,
    pub completion_criteria: Vec<String>,
    pub depends_on: Vec<TaskId>,
    /// Of the same project and still open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<MilestoneId>,
    /// The conversation the task is made from. It is linked together with the creation.
    pub conversation: Option<ConversationId>,
}

impl NewTask {
    pub fn new(project_id: ProjectId, title: impl Into<String>) -> Self {
        Self {
            project_id,
            title: title.into(),
            description: None,
            priority: ProductTaskPriority::Normal,
            tags: Vec::new(),
            completion_criteria: Vec::new(),
            depends_on: Vec::new(),
            milestone_id: None,
            conversation: None,
        }
    }
}

/// Fields left at `None` stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TaskPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `Some(None)` removes the description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<ProductTaskPriority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

/// Every change needs the expected revision of the task, except for those that leave it as it is:
/// the two about the link of a conversation, the two about the notice that the task can start and
/// the one about the agent of a role.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskChange {
    Edit(TaskPatch),
    /// The task goes to the end of its new status. See [`crate::allowed_statuses`].
    SetStatus {
        status: ProductTaskStatus,
        /// Only with [`ProductTaskStatus::Blocked`].
        blocked_reason: Option<String>,
    },
    /// The new criterion is the last one.
    AddCriterion {
        text: String,
    },
    /// A different text clears the check.
    EditCriterion {
        id: String,
        text: String,
    },
    RemoveCriterion {
        id: String,
    },
    SetCriterionChecked {
        id: String,
        checked: bool,
    },
    /// Checks criteria and sets the status in one step: either all of it happens or nothing.
    SetProgress {
        check: Vec<String>,
        uncheck: Vec<String>,
        /// `None` keeps it, also when all criteria are checked.
        status: Option<ProductTaskStatus>,
        /// Only with [`ProductTaskStatus::Blocked`].
        blocked_reason: Option<String>,
    },
    /// Replaces all dependencies.
    SetDependencies(Vec<TaskId>),
    /// Puts the task into a milestone of its project that is still open, in place of the one it has,
    /// or into none.
    SetMilestone(Option<MilestoneId>),
    /// Replaces the design principles chosen for the task. One that is not chosen yet must be of the
    /// project of the task and not disabled.
    SetPrinciples(Vec<ProjectAssetId>),
    /// Whether to tell the user once everything the task depends on is done.
    SetReadyReminder(bool),
    /// The user knows that the task can start. Does nothing while it cannot, and leaves the
    /// revision as it is.
    SeeReady,
    /// The user started the task although it waits, so the end of that wait is no news. A later wait
    /// is announced again. Leaves the revision as it is.
    ForgoReadyNotice,
    /// Moves the task behind `after`, which has the same status, or to the front.
    Reorder {
        after: Option<TaskId>,
    },
    SetArchived(bool),
    Delete,
    LinkConversation(ConversationId),
    UnlinkConversation(ConversationId),
    /// Which agent has a role in the task, by the name of its configuration. `None` is the default
    /// one. Runs that started keep the agents they have.
    SetRoleAgent {
        role: ProductRole,
        agent: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewMilestone {
    pub project_id: ProjectId,
    pub title: String,
    pub description: Option<String>,
    pub start_date: Option<LocalDate>,
    pub due_date: Option<LocalDate>,
}

impl NewMilestone {
    pub fn new(project_id: ProjectId, title: impl Into<String>) -> Self {
        Self {
            project_id,
            title: title.into(),
            description: None,
            start_date: None,
            due_date: None,
        }
    }
}

/// Fields left at `None` stay as they are, `Some(None)` removes the value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MilestonePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_date: Option<Option<LocalDate>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_date: Option<Option<LocalDate>>,
}

/// Every change needs the expected revision of the milestone. None of them changes a task, except
/// that [`MilestoneChange::Delete`] takes its tasks out of the milestone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneChange {
    Edit(MilestonePatch),
    /// See [`crate::allowed_milestone_statuses`].
    SetStatus {
        status: ProductMilestoneStatus,
        /// The user knows that tasks are unfinished and completes the milestone all the same.
        /// Without it that is [`crate::CommandError::UnfinishedTasks`].
        despite_unfinished: bool,
    },
    /// Moves the milestone behind `after`, which is of the same project, or to the front.
    Reorder {
        after: Option<MilestoneId>,
    },
    Delete,
}

/// Stored without space around the text. See [`crate::MILESTONE_NOTE_MAX_CHARS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewMilestoneNote {
    pub milestone_id: MilestoneId,
    pub text: String,
    /// What [`crate::note_basis`] gave when the author read the milestone and its tasks. If it is
    /// another one by now, the command is refused with [`crate::CommandError::NoteOutdated`].
    pub basis: String,
    /// Where it was written, in the project of the milestone.
    pub conversation: ConversationId,
}

/// Texts are stored without space around them. See [`crate::ASSET_TITLE_MAX_CHARS`],
/// [`crate::PRINCIPLE_MAX_CHARS`] and [`crate::DIAGRAM_MAX_CHARS`] for how long they may be.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewAsset {
    pub project_id: ProjectId,
    pub content: AssetContent,
    /// [`AssetUsage::Disabled`] for a diagram.
    pub usage: AssetUsage,
}

/// Fields left at `None` stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AssetPatch {
    /// Of the same kind. Becomes a new version, unless the current one says the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<AssetContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<AssetUsage>,
}

/// Every change needs the expected revision of the asset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetChange {
    Edit(AssetPatch),
    /// Writes a new version with the content of an earlier one. Does nothing if that is what the
    /// current one says. The usage stays.
    Restore {
        version: u32,
    },
    /// Moves the asset behind `after`, which is of the same project, or to the front.
    Reorder {
        after: Option<ProjectAssetId>,
    },
    /// Also deletes all versions and takes the asset out of the tasks that name it.
    Delete,
}

/// See [`crate::MEMORY_MAX_CHARS`] and [`crate::MEMORY_TITLE_MAX_CHARS`] for how long a content may
/// be. Tags are stored in lower case and sorted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewMemory {
    pub place: MemoryPlace,
    pub content: MemoryContent,
    pub always: bool,
    /// The conversation it comes from.
    pub source: Option<ConversationId>,
    /// Found by the program in what was said, not written down by anyone.
    pub is_extracted: bool,
}

/// Where a memory applies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPlace {
    Global,
    Project(ProjectId),
    Conversation(ConversationId),
}

/// Fields left at `None` stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MemoryPatch {
    /// Becomes a new version, unless the current one says the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<MemoryContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<MemoryPlace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub always: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback: Option<MemoryFeedback>,
}

/// Every change needs the expected revision of the memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryChange {
    Edit(MemoryPatch),
    /// Writes a new version with the content of an earlier one. Does nothing if that is what the
    /// current one says. The state stays.
    Restore {
        version: u32,
    },
    SetState(MemoryState),
    /// Remembers that these are no duplicates of the memory, which also holds the other way round.
    KeepApart(Vec<MemoryId>),
    /// The user still wants it although it was not used for long.
    KeepUnused,
    /// Also deletes all versions.
    Delete,
}

/// `keep` gets `content` as a new version, the others are archived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MemoryMerge {
    pub keep: MemoryId,
    pub content: MemoryContent,
    pub others: Vec<(MemoryId, ExpectedRevision)>,
}

/// Every change needs the expected revision of the conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationChange {
    /// Replaces all labels. One that differs only in case from a label in use is that label.
    SetLabels(Vec<String>),
}
