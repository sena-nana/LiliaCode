use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use lilia_contracts::{
    Actor, AssetVersion, ConflictKind, ConversationId, LocalDate, MemoryContent, MemoryId,
    MemoryVersion, MilestoneId, MilestoneNote, Page, PageRequest, ProductAssignment,
    ProductCommandMeta, ProductConversation, ProductEntity, ProductEntityKind, ProductError,
    ProductEvent, ProductEventSequence, ProductMemory, ProductMilestone, ProductResult,
    ProductRevision, ProductRole, ProductTask, Project, ProjectAsset, ProjectAssetId, ProjectId,
    TaskId, TaskSignal,
};
use lilia_storage::{
    NewProductEvent, ProductRepository, ProductTx, SqliteProductStore, UnreadableTask,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::notify::Subscribers;
use crate::{
    AssetVersions, CommandError, CommandOutcome, CommandResult, CommandValue, MemoryVersions,
    MilestoneOverview, ProductCommand, Subscription, asset, conversation, memory, milestone,
    milestone_overview, task,
};

/// Subscribers hear only of the commands of their own service, so a store must have one service.
pub struct ProductService {
    store: Arc<SqliteProductStore>,
    subscribers: Subscribers,
}

/// What every rule needs to know besides the command.
pub(crate) struct Context<'a> {
    pub actor: &'a Actor,
    pub now: i64,
}

/// What a command did. `events` has one entry for each entity that changed or is gone.
pub(crate) struct Applied {
    pub value: CommandValue,
    pub events: Vec<AppliedEvent>,
}

pub(crate) struct AppliedEvent {
    pub entity: ProductEntityKind,
    pub entity_id: String,
    pub action: &'static str,
    pub revision: Option<ProductRevision>,
    pub signals: Vec<TaskSignal>,
}

/// Kept under the idempotency key. `request` tells whether a repeated key is a repeated command.
#[derive(Serialize, Deserialize)]
struct StoredResult {
    request: Value,
    value: CommandValue,
    events: Vec<ProductEvent>,
}

/// Takes what a deleted memory said out of the stored results. A command that is repeated with one of
/// their keys is refused from then on instead of being executed again.
pub(crate) fn forget_memory(tx: &ProductTx<'_>, id: &MemoryId) -> Result<(), CommandError> {
    fn clear(entity: &mut ProductEntity, id: &MemoryId) -> bool {
        match entity {
            ProductEntity::Memory(memory) if &memory.id == id => {
                memory.content = MemoryContent::default();
                true
            }
            _ => false,
        }
    }
    for (key, json) in tx.command_results_that_name(id.as_str())? {
        let Ok(mut stored) = serde_json::from_str::<StoredResult>(&json) else {
            continue;
        };
        let is_in_it = match &mut stored.value {
            CommandValue::Entity(entity) => clear(entity, id),
            CommandValue::MergeUndone { kept, restored, .. } => {
                let mut entities = std::iter::once(&mut **kept).chain(restored);
                entities.any(|entity| clear(entity, id))
            }
            _ => false,
        };
        if is_in_it {
            stored.request = Value::Null;
            let json = serde_json::to_string(&stored).map_err(unusable)?;
            tx.replace_command_result(&key, &json)?;
        }
    }
    Ok(())
}

impl ProductService {
    pub fn new(store: Arc<SqliteProductStore>) -> Self {
        Self {
            store,
            subscribers: Subscribers::default(),
        }
    }

    /// Runs a command completely or not at all.
    ///
    /// `meta.actor` is required and must come from the host. The same idempotency key with the same
    /// actor and command returns the first result again, with another one it is an error. A key is
    /// remembered for the next 4096 successful commands; after that it counts as unused.
    pub fn execute(&self, meta: &ProductCommandMeta, command: &ProductCommand) -> CommandResult {
        let outcome = self.store.transact(|tx| run(tx, meta, command))?;
        if let Some(last) = outcome.events.last()
            && !outcome.duplicate
        {
            self.subscribers.announce(last.sequence);
        }
        Ok(outcome)
    }

    /// Whether [`Self::execute`] would succeed now. The command runs for real and is then undone, so
    /// every rule counts, and nothing is stored or announced. Must not be called inside `transact`:
    /// it waits for the same lock.
    pub fn check(
        &self,
        meta: &ProductCommandMeta,
        command: &ProductCommand,
    ) -> Result<(), CommandError> {
        let Err(Undone(result)) = self.store.transact(|tx| {
            // Only a failure makes the store undo what was written.
            Err::<Infallible, _>(Undone(run(tx, meta, command)))
        });
        result.map(drop)
    }

    /// The events after `cursor`, oldest first. The numbers may have gaps. Continue from the last
    /// event of the page; `next` is set while more follow.
    pub fn events_after(
        &self,
        cursor: ProductEventSequence,
        limit: u32,
    ) -> ProductResult<Page<ProductEvent>> {
        self.store.events_after(&PageRequest {
            after: Some(cursor),
            limit,
        })
    }

    /// The end of the event log. To follow the data: take this cursor, read, then subscribe to
    /// what comes after it.
    pub fn cursor(&self) -> ProductResult<ProductEventSequence> {
        self.store.last_event_sequence()
    }

    /// Follows the events after `cursor`:
    ///
    /// ```no_run
    /// # fn follow(service: std::sync::Arc<lilia_product::ProductService>)
    /// # -> lilia_contracts::ProductResult<()> {
    /// let mut subscription = service.subscribe(service.cursor()?);
    /// std::thread::spawn(move || {
    ///     while let Some(news) = subscription.next() {
    ///         // `news.service` answers what the events are about. Do not capture `service`:
    ///         // this thread would keep it alive and never end.
    ///     }
    /// });
    /// # Ok(()) }
    /// ```
    pub fn subscribe(self: &Arc<Self>, cursor: ProductEventSequence) -> Subscription {
        self.subscribers.subscribe(Arc::downgrade(self), cursor)
    }

    pub fn project(&self, id: &ProjectId) -> ProductResult<Project> {
        self.store.get_project(id)
    }

    pub fn task(&self, id: &TaskId) -> ProductResult<ProductTask> {
        self.store.get_task(id)
    }

    /// In their order within each status, archived ones included. Tasks that cannot be read are
    /// only in [`Self::unreadable_tasks_in_project`].
    pub fn tasks_in_project(&self, project_id: &ProjectId) -> ProductResult<Vec<ProductTask>> {
        self.store.list_project_tasks(project_id)
    }

    /// [`crate::TaskChange::Delete`] is the only change they accept.
    pub fn unreadable_tasks_in_project(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<UnreadableTask>> {
        self.store.list_unreadable_project_tasks(project_id)
    }

    /// The roles of a task that have an agent of their own, see
    /// [`crate::TaskChange::SetRoleAgent`].
    pub fn task_agents(&self, id: &TaskId) -> ProductResult<BTreeMap<ProductRole, String>> {
        Ok(role_agents(&self.store.list_task_assignments(id)?))
    }

    /// In their order, completed and cancelled ones included.
    pub fn milestones_in_project(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<ProductMilestone>> {
        self.store.list_project_milestones(project_id)
    }

    pub fn milestone(&self, id: &MilestoneId) -> ProductResult<ProductMilestone> {
        let kind = ProductEntityKind::Milestone;
        match self.store.get_entity(kind, id.as_str())? {
            ProductEntity::Milestone(milestone) => Ok(milestone),
            _ => Err(ProductError::NotFound {
                entity: "milestone".into(),
                id: id.as_str().into(),
            }),
        }
    }

    /// The last note of each milestone that has one. [`crate::note_state`] tells whether it still
    /// fits.
    pub fn milestone_notes(&self, project_id: &ProjectId) -> ProductResult<Vec<MilestoneNote>> {
        self.store.list_milestone_notes(project_id)
    }

    /// The milestones as [`Self::milestones_in_project`], each with what follows from its tasks.
    /// `today` is the date where the user is.
    pub fn milestone_overviews(
        &self,
        project_id: &ProjectId,
        today: LocalDate,
    ) -> ProductResult<Vec<MilestoneOverview>> {
        let milestones = self.milestones_in_project(project_id)?;
        let tasks = self.tasks_in_project(project_id)?;
        Ok(milestones
            .into_iter()
            .map(|one| milestone_overview(one, &tasks, today))
            .collect())
    }

    /// In their order, disabled ones included. See also [`Self::unreadable_assets`].
    pub fn assets_in_project(&self, project_id: &ProjectId) -> ProductResult<Vec<ProjectAsset>> {
        self.store.list_project_assets(project_id)
    }

    /// Those whose content cannot be read, with their revisions. They can only be deleted.
    pub fn unreadable_assets(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<(ProjectAssetId, ProductRevision)>> {
        self.store.list_unreadable_assets(project_id)
    }

    pub fn asset(&self, id: &ProjectAssetId) -> ProductResult<ProjectAsset> {
        self.store.get_asset(id)
    }

    /// At most `limit` versions below `before`, or from the current one on, which is included.
    /// Continue below the last one while there are older ones. [`crate::asset_changes`] tells how
    /// one differs from another.
    pub fn asset_versions(
        &self,
        id: &ProjectAssetId,
        before: Option<u32>,
        limit: u32,
    ) -> ProductResult<AssetVersions> {
        let limit = limit.clamp(1, 500);
        let (items, has_older) = self.store.list_asset_versions(id, before, limit)?;
        Ok(AssetVersions { items, has_older })
    }

    /// `None` if the asset has no such version or is gone.
    pub fn asset_version(
        &self,
        id: &ProjectAssetId,
        number: u32,
    ) -> ProductResult<Option<AssetVersion>> {
        self.store.get_asset_version(id, number)
    }

    /// Of every scope and state, the last changed first.
    pub fn memories(&self) -> ProductResult<Vec<ProductMemory>> {
        self.store.list_memories()
    }

    pub fn memory(&self, id: &MemoryId) -> ProductResult<ProductMemory> {
        self.store.get_memory(id)
    }

    /// As [`Self::asset_versions`].
    pub fn memory_versions(
        &self,
        id: &MemoryId,
        before: Option<u32>,
        limit: u32,
    ) -> ProductResult<MemoryVersions> {
        let limit = limit.clamp(1, 500);
        let (items, has_older) = self.store.list_memory_versions(id, before, limit)?;
        Ok(MemoryVersions { items, has_older })
    }

    /// `None` if the memory has no such version or is gone.
    pub fn memory_version(
        &self,
        id: &MemoryId,
        number: u32,
    ) -> ProductResult<Option<MemoryVersion>> {
        self.store.get_memory_version(id, number)
    }

    /// The active memories that contain one of `words`, see
    /// [`SqliteProductStore::search_memories`].
    pub fn search_memories(
        &self,
        words: &[&str],
        limit: usize,
    ) -> ProductResult<Vec<(MemoryId, f64)>> {
        self.store.search_memories(words, limit)
    }

    /// Counts that the agent was given these memories with a message, which is no change of them.
    pub fn count_provided_memories(&self, ids: &[MemoryId]) -> ProductResult<()> {
        self.store.count_provided_memories(ids, unix_ms())
    }

    pub fn conversation(&self, id: &ConversationId) -> ProductResult<ProductConversation> {
        self.store.get_conversation(id)
    }

    /// Archived ones included.
    pub fn conversations_of_task(&self, id: &TaskId) -> ProductResult<Vec<ProductConversation>> {
        let mut conversations = self.store.list_conversations()?;
        conversations.retain(|conversation| conversation.task_id.as_ref() == Some(id));
        Ok(conversations)
    }
}

pub fn role_agents(assignments: &[ProductAssignment]) -> BTreeMap<ProductRole, String> {
    let agent_of = |role: ProductRole| {
        let of_role = |one: &&ProductAssignment| one.role == role.as_str();
        let agent = assignments.iter().find(of_role)?.agent_profile_id.clone()?;
        Some((role, agent))
    };
    ProductRole::ALL.into_iter().filter_map(agent_of).collect()
}

struct Undone(CommandResult);

impl From<ProductError> for Undone {
    fn from(error: ProductError) -> Self {
        Self(Err(error.into()))
    }
}

fn run(tx: &ProductTx<'_>, meta: &ProductCommandMeta, command: &ProductCommand) -> CommandResult {
    let actor = meta
        .actor
        .as_ref()
        .ok_or_else(|| ProductError::InvalidInput {
            field: "actor".into(),
            message: "the host must say who gives the command".into(),
        })?;
    let context = &Context {
        actor,
        now: unix_ms(),
    };
    let request = serde_json::to_value((actor, command.without_commit())).map_err(unusable)?;
    if let Some(stored) = tx.command_result(&meta.idempotency_key)? {
        let stored: StoredResult = serde_json::from_str(&stored).map_err(unusable)?;
        if stored.request != request {
            return Err(CommandError::Product(ProductError::Conflict {
                conflict: ConflictKind::DuplicateIdempotency,
                message: "the idempotency key was used for another command".into(),
            }));
        }
        return Ok(CommandOutcome {
            value: stored.value,
            events: stored.events,
            duplicate: true,
        });
    }

    let applied = match command {
        ProductCommand::CreateTask(new) => {
            expect_nothing(meta)?;
            task::create(tx, context, new)?
        }
        ProductCommand::CreateTasks(new) => {
            expect_nothing(meta)?;
            task::create_many(tx, context, new)?
        }
        ProductCommand::ChangeTask { id, change } => {
            task::change(tx, context, id, meta.expected_revision, change)?
        }
        ProductCommand::CreateMilestone(new) => {
            expect_nothing(meta)?;
            milestone::create(tx, new)?
        }
        ProductCommand::ChangeMilestone { id, change } => {
            milestone::change(tx, id, meta.expected_revision, change)?
        }
        ProductCommand::SaveMilestoneNote(new) => {
            expect_nothing(meta)?;
            milestone::save_note(tx, context, new)?
        }
        ProductCommand::CreateAsset(new) => {
            expect_nothing(meta)?;
            asset::create(tx, context, new)?
        }
        ProductCommand::ChangeAsset { id, change } => {
            asset::change(tx, context, id, meta.expected_revision, change)?
        }
        ProductCommand::CreateMemory(new) => {
            expect_nothing(meta)?;
            memory::create(tx, context, new)?
        }
        ProductCommand::ChangeMemory { id, change } => {
            memory::change(tx, context, id, meta.expected_revision, change)?
        }
        ProductCommand::MergeMemories(merge) => {
            memory::merge(tx, context, meta.expected_revision, merge)?
        }
        ProductCommand::UndoMemoryMerge { id, version } => {
            expect_nothing(meta)?;
            memory::undo_merge(tx, context, id, *version)?
        }
        ProductCommand::ChangeConversation { id, change } => {
            conversation::change(tx, id, meta.expected_revision, change)?
        }
    };

    let caused_by_run = match context.actor {
        Actor::Workflow { run } => Some(run.clone()),
        Actor::Agent { session } => tx.run_at_work_in(session)?,
        Actor::User | Actor::Remote { .. } => None,
    };
    let events = applied
        .events
        .iter()
        .map(|event| {
            tx.append_event(NewProductEvent {
                command_id: &meta.command_id,
                entity: event.entity,
                entity_id: &event.entity_id,
                action: event.action,
                revision: event.revision,
                actor: context.actor,
                occurred_at: context.now,
                caused_by_run: caused_by_run.as_ref(),
                signals: &event.signals,
            })
        })
        .collect::<ProductResult<_>>()?;
    let stored = StoredResult {
        request,
        value: applied.value,
        events,
    };
    tx.store_command_result(
        &meta.idempotency_key,
        &meta.command_id,
        &serde_json::to_string(&stored).map_err(unusable)?,
    )?;
    Ok(CommandOutcome {
        value: stored.value,
        events: stored.events,
        duplicate: false,
    })
}

fn expect_nothing(meta: &ProductCommandMeta) -> ProductResult<()> {
    if meta.expected_revision.is_some() {
        return Err(ProductError::InvalidInput {
            field: "expected_revision".into(),
            message: "something new has no revision to expect".into(),
        });
    }
    Ok(())
}

fn unusable(error: serde_json::Error) -> ProductError {
    ProductError::Unavailable {
        message: format!("stored command result: {error}"),
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}
