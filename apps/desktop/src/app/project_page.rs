//! The tasks, milestones and design principles of the projects: loading, live updates and the user's changes.

mod assets;
mod automations;
mod milestones;
mod overview;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lilia_contracts::{
    Actor, ConversationId, IdempotencyKey, MilestoneId, ProductCommandMeta, ProductEntityKind,
    ProductError, ProductEvent, ProductEventSequence, ProductResult, ProductRevision, ProductTask,
    ProductTaskStatus, ProjectAssetId, ProjectId, TaskId,
};
use lilia_harness::{HarnessError, LiliaHarnessRuntime};
use lilia_product::{
    CommandError, CommandOutcome, CommandValue, MILESTONE_NOTE_SAVED, NewTask, ProductCommand,
    ProductService, TaskChange, TaskPatch, readiness,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use self::assets::show_loaded_assets;
use self::milestones::{settle_milestones, show_loaded_milestones};
use super::tasks::{Policy, Task, TaskKey, TaskOutcome};
use super::workbench::apply_project_defaults;
use super::{DesktopError, LiliaDesktopApp};
use crate::messages::{
    ChangeResult, DesktopMessage, MemoryMsg, NewTaskFrom, OwnChanges, PendingConfirmAction,
    ProjectPageMsg, TaskChangeDone, TaskChangeResult, TasksLoaded,
};
use crate::store::{
    Answer, AssetsStoreStoreFields, ComposerStoreStoreFields, ConversationStoreStoreFields,
    MilestoneField, NewTaskDraft, NewTaskDraftStoreFields, ProjectPageStoreStoreFields,
    ProjectPageView, ShellStoreStoreFields, TaskAgents, TaskField, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, archive_message, delete_message, edit_draft,
    show_asset, show_project_view, show_run, task_untracked,
};

const GONE: &str = "任务已不存在";
const CYCLE: &str = "它在等待当前任务，不能互相依赖";
pub(super) const SAVE_FAILED: &str = "没有保存成功，请重试";
/// How often to look again if others keep changing a task while something is added to it.
const ADDING_TRIES: usize = 4;
/// How long a closing window waits for its text before another request to close it counts.
const CLOSING_PATIENCE: Duration = Duration::from_secs(2);

/// Held while a command runs, so whoever reads the tasks first and this afterwards knows of every
/// own change in what was read.
#[derive(Clone, Default)]
pub(super) struct OwnLog(Arc<Mutex<HashMap<WindowId, OwnChanges>>>);

#[derive(Default)]
pub(super) struct ProjectPage {
    pub(super) own: OwnLog,
    following: bool,
    /// The last text sent for each field, until its result is shown.
    saving: HashMap<(WindowId, String, TaskField), (u64, String)>,
    saving_milestones: HashMap<(WindowId, String, MilestoneField), (u64, String)>,
    saves: u64,
    /// Changes of each window whose results are not shown yet.
    running: HashMap<WindowId, usize>,
    closing: HashMap<WindowId, (Closing, Instant)>,
    looks: overview::Looks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Closing {
    Window,
    Quit,
}

/// What the user wants of a task. It becomes a change when its turn comes.
enum Edit {
    Change(TaskChange),
    AddCriterion(String),
    AddTag(String),
    RemoveTag(String),
    AddDependency(TaskId),
    RemoveDependency(TaskId),
    JoinMilestone(MilestoneId),
    LeaveMilestone(MilestoneId),
    AddPrinciple(ProjectAssetId),
    RemovePrinciple(ProjectAssetId),
}

impl Edit {
    /// Whether it stands beside what others do to the task meanwhile.
    fn fits_any_version(&self) -> bool {
        match self {
            Self::Change(change) => matches!(change, TaskChange::SetReadyReminder(_)),
            _ => true,
        }
    }

    /// `None` if the task already says so.
    fn on(&self, task: &ProductTask) -> Option<TaskChange> {
        let mut tags = task.tags.clone();
        let mut depends_on = task.depends_on.clone();
        match self {
            Self::Change(change) => return Some(change.clone()),
            Self::AddCriterion(text) => {
                return Some(TaskChange::AddCriterion { text: text.clone() });
            }
            Self::AddTag(tag) if !tags.contains(tag) => tags.push(tag.clone()),
            Self::RemoveTag(tag) if tags.contains(tag) => tags.retain(|other| other != tag),
            Self::AddTag(_) | Self::RemoveTag(_) => return None,
            Self::JoinMilestone(id) => {
                let same = task.milestone_id.as_ref() == Some(id);
                return (!same).then(|| TaskChange::SetMilestone(Some(id.clone())));
            }
            Self::LeaveMilestone(id) => {
                let still_in = task.milestone_id.as_ref() == Some(id);
                return still_in.then_some(TaskChange::SetMilestone(None));
            }
            Self::AddDependency(id) | Self::RemoveDependency(id) => {
                depends_on.retain(|other| other != id);
                if matches!(self, Self::AddDependency(_)) {
                    depends_on.push(id.clone());
                }
                let same = depends_on.len() == task.depends_on.len();
                return (!same).then_some(TaskChange::SetDependencies(depends_on));
            }
            Self::AddPrinciple(id) => {
                let mut chosen = task.principle_ids.clone();
                if chosen.contains(id) {
                    return None;
                }
                chosen.push(id.clone());
                return Some(TaskChange::SetPrinciples(chosen));
            }
            Self::RemovePrinciple(id) => {
                let mut chosen = task.principle_ids.clone();
                chosen.retain(|other| other != id);
                let same = chosen.len() == task.principle_ids.len();
                return (!same).then_some(TaskChange::SetPrinciples(chosen));
            }
        }
        Some(TaskChange::Edit(TaskPatch {
            tags: Some(tags),
            ..TaskPatch::default()
        }))
    }
}

/// What is changed at the revision the user saw.
pub(super) trait Revised: Clone {
    /// What the service calls it.
    const ENTITY: &'static str;
    fn key(&self) -> (&str, ProductRevision);
    fn changed(outcome: &CommandOutcome) -> Option<&Self>;
    /// How it is now, if that is why the command failed.
    fn current(error: &CommandError) -> Option<&Self>;
    /// Why the command failed otherwise, for the user.
    fn refusal(_error: &CommandError) -> &'static str {
        SAVE_FAILED
    }
}

impl OwnLog {
    fn of(&self, window: WindowId) -> OwnChanges {
        let log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        log.get(&window).cloned().unwrap_or_default()
    }

    fn run(
        &self,
        window: WindowId,
        service: &ProductService,
        id: &TaskId,
        seen: ProductRevision,
        change: TaskChange,
    ) -> Result<CommandOutcome, CommandError> {
        let needs_revision = !matches!(
            change,
            TaskChange::LinkConversation(_)
                | TaskChange::UnlinkConversation(_)
                | TaskChange::SetRoleAgent { .. }
        );
        let command = ProductCommand::ChangeTask {
            id: id.clone(),
            change,
        };
        if needs_revision {
            return self.run_on(window, service, id.as_str(), seen, &command);
        }
        let _log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        service.execute(&user_command()?, &command)
    }

    /// Runs `command` on the revision of `id` that the user saw, or on the last own one if only the
    /// user changed it since.
    fn run_on(
        &self,
        window: WindowId,
        service: &ProductService,
        id: &str,
        seen: ProductRevision,
        command: &ProductCommand,
    ) -> Result<CommandOutcome, CommandError> {
        let mut log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let own = log.entry(window).or_default();
        let from = own.get(id).filter(|own| covers(**own, seen));
        let (first, expected) = from.copied().unwrap_or((seen, seen));
        let mut meta = user_command()?;
        meta.expected_revision = Some(expected.into());
        let outcome = service.execute(&meta, command)?;
        match &outcome.value {
            CommandValue::Entity(entity) => {
                own.insert(id.to_owned(), (first, entity.revision()));
            }
            CommandValue::Entities(_) | CommandValue::MergeUndone { .. } => {}
            CommandValue::Deleted { .. } => {
                own.remove(id);
                // What referred to it changed along.
                for event in &outcome.events {
                    let Some(revision) = event.revision else {
                        continue;
                    };
                    let after = ProductRevision::new(revision)?;
                    let before = ProductRevision::new(revision.saturating_sub(1).max(1))?;
                    let earlier = own.get(&event.entity_id).filter(|own| own.1 == before);
                    let first = earlier.map_or(before, |own| own.0);
                    own.insert(event.entity_id.clone(), (first, after));
                }
            }
        }
        Ok(outcome)
    }

    /// Runs `command`, again if others changed `seen` meanwhile and it still `stands`.
    pub(super) fn apply_to<T: Revised>(
        &self,
        window: WindowId,
        service: &ProductService,
        mut seen: T,
        command: &ProductCommand,
        stands: impl Fn(&T, &T) -> bool,
    ) -> ChangeResult<T> {
        let mut tries = 0;
        loop {
            tries += 1;
            let (id, revision) = seen.key();
            let error = match self.run_on(window, service, id, revision, command) {
                Ok(outcome) => {
                    let saved = T::changed(&outcome).cloned().map(Box::new);
                    return saved.map_or(ChangeResult::Deleted, ChangeResult::Saved);
                }
                Err(error) => error,
            };
            let Some(current) = T::current(&error) else {
                return match error {
                    CommandError::Product(ProductError::NotFound { entity, .. })
                        if entity == T::ENTITY =>
                    {
                        ChangeResult::Deleted
                    }
                    error => ChangeResult::Refused(T::refusal(&error).into()),
                };
            };
            if !stands(&seen, current) || tries == ADDING_TRIES {
                return ChangeResult::Late(Box::new(current.clone()));
            }
            seen = current.clone();
        }
    }

    /// The task the edit was made to, what it became, and how that went.
    fn apply(
        &self,
        window: WindowId,
        service: &ProductService,
        seen: ProductTask,
        edit: &Edit,
    ) -> (ProductTask, Option<TaskChange>, TaskChangeResult) {
        let mut before = seen;
        let mut tries = 0;
        loop {
            if edit.fits_any_version() {
                match service.task(&before.id) {
                    Ok(task) => before = task,
                    Err(error) => {
                        let message = refusal(&error, before.archived);
                        return (before, None, TaskChangeResult::Refused(message));
                    }
                }
            }
            let Some(change) = edit.on(&before) else {
                let same = Box::new(before.clone());
                return (before, None, TaskChangeResult::Saved(same));
            };
            tries += 1;
            let ran = self.run(window, service, &before.id, before.revision, change.clone());
            let result = match ran {
                Ok(outcome) => outcome.task().map_or(TaskChangeResult::Deleted, |task| {
                    TaskChangeResult::Saved(Box::new(task.clone()))
                }),
                Err(error) => match error.current_task() {
                    Some(_) if edit.fits_any_version() => {
                        if tries < ADDING_TRIES {
                            continue;
                        }
                        TaskChangeResult::Refused(SAVE_FAILED.into())
                    }
                    Some(task) => TaskChangeResult::Late(Box::new(task.clone())),
                    None => TaskChangeResult::Refused(match (&error, &change) {
                        (
                            _,
                            TaskChange::LinkConversation(_) | TaskChange::UnlinkConversation(_),
                        ) => link_refusal(&error),
                        (CommandError::DependencyCycle { .. }, _) => CYCLE.into(),
                        (CommandError::Product(error), TaskChange::SetMilestone(_)) => {
                            milestones::joining_refusal(error, before.archived)
                        }
                        (CommandError::Product(error), TaskChange::SetPrinciples(_)) => {
                            assets::choosing_refusal(error, before.archived)
                        }
                        (CommandError::Product(error), _) => refusal(error, before.archived),
                        _ => SAVE_FAILED.into(),
                    }),
                },
            };
            return (before, Some(change), result);
        }
    }
}

fn covers(own: (ProductRevision, ProductRevision), revision: ProductRevision) -> bool {
    own.0.get() <= revision.get() && revision.get() <= own.1.get()
}

pub(super) fn user_command() -> ProductResult<ProductCommandMeta> {
    let key = uuid::Uuid::new_v4().to_string();
    let mut meta = ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key)?)?;
    meta.actor = Some(Actor::User);
    Ok(meta)
}

fn refusal(error: &ProductError, archived: bool) -> String {
    match error {
        ProductError::NotFound { .. } => GONE.into(),
        ProductError::InvalidState { .. } if archived => "任务已归档，请先取消归档再修改".into(),
        ProductError::InvalidState { .. } => "已完成或已取消的任务，请先改回待开始或进行中".into(),
        ProductError::InvalidInput { .. } => "内容不完整，没有保存".into(),
        _ => SAVE_FAILED.into(),
    }
}

fn link_refusal(error: &CommandError) -> String {
    match error {
        CommandError::Product(ProductError::NotFound { .. }) => "会话或任务已不存在".into(),
        CommandError::Product(ProductError::InvalidState { .. }) => {
            "这个会话已关联其他任务，或与任务不在同一个项目".into()
        }
        _ => SAVE_FAILED.into(),
    }
}

/// The entities that `events` changed, each with whether an agent did it. `None` if the page has
/// nothing to read anew.
fn changed_by(mut events: Vec<ProductEvent>) -> Option<Vec<(String, bool)>> {
    let relevant = |entity: &str| {
        entity == ProductEntityKind::Task.as_str()
            || entity == ProductEntityKind::Milestone.as_str()
            || entity == ProductEntityKind::Conversation.as_str()
            || entity == ProductEntityKind::Assignment.as_str()
            || entity == ProductEntityKind::ProjectAsset.as_str()
    };
    events.retain(|event| relevant(&event.entity));
    if events.is_empty() {
        return None;
    }
    let changed = events
        .into_iter()
        .filter(|event| event.action != MILESTONE_NOTE_SAVED);
    let by_agent = |event: &ProductEvent| matches!(event.actor, Some(Actor::Agent { .. }));
    Some(
        changed
            .map(|event| (event.entity_id.clone(), by_agent(&event)))
            .collect(),
    )
}

fn load(service: &ProductService, harness: &LiliaHarnessRuntime) -> ProductResult<TasksLoaded> {
    let store = harness.product_store();
    let mut loaded = TasksLoaded::default();
    for project in store.list_projects()? {
        let id = project.id.as_str().to_owned();
        loaded.projects.insert(id.clone());
        let read = service.tasks_in_project(&project.id).and_then(|tasks| {
            let milestones = service.milestones_in_project(&project.id)?;
            Ok((tasks, milestones, service.milestone_notes(&project.id)?))
        });
        match read {
            Ok((tasks, milestones, notes)) => {
                loaded.tasks.extend(tasks);
                loaded.milestones.extend(milestones);
                loaded.milestone_notes.extend(notes);
            }
            Err(_) => {
                loaded.failed_projects.insert(id.clone());
            }
        }
        match service.assets_in_project(&project.id) {
            Ok(principles) => loaded.assets.extend(principles),
            Err(_) => {
                loaded.failed_assets.insert(id.clone());
            }
        }
        if let Ok(unreadable) = service.unreadable_tasks_in_project(&project.id)
            && !unreadable.is_empty()
        {
            loaded.unreadable.insert(id, unreadable.len());
        }
    }
    for conversation in store.list_conversations()? {
        if let Some(task) = conversation.task_id {
            loaded.conversation_tasks.insert(
                conversation.id.as_str().to_owned(),
                task.as_str().to_owned(),
            );
        }
    }
    Ok(loaded)
}

/// Creates a conversation for `task` in its project.
fn start_conversation(
    harness: &LiliaHarnessRuntime,
    task: &ProductTask,
) -> Result<ConversationId, String> {
    let service = harness.product_service();
    let conversation = create_conversation(harness, &task.project_id, &task.title, |id| {
        link(service, id, &task.id)
    })?;
    forgo_ready_notice(service, &task.id);
    Ok(conversation)
}

fn forgo_ready_notice(service: &ProductService, task: &TaskId) {
    if let Ok(meta) = user_command() {
        let (id, change) = (task.clone(), TaskChange::ForgoReadyNotice);
        let command = ProductCommand::ChangeTask { id, change };
        // If that fails they are told about a task they already started.
        let _ = service.execute(&meta, &command);
    }
}

/// Nothing stays behind if the creation or `prepare` fails.
fn create_conversation(
    harness: &LiliaHarnessRuntime,
    project: &ProjectId,
    title: &str,
    prepare: impl FnOnce(&ConversationId) -> Result<(), String>,
) -> Result<ConversationId, String> {
    let failed = |error: HarnessError| match error {
        HarnessError::Storage(ProductError::NotFound { .. }) => GONE.to_owned(),
        _ => String::from("没有创建成功，请重试"),
    };
    let store = harness.product_store();
    let project = store
        .get_project(project)
        .map_err(|error| failed(error.into()))?;
    let conversation = harness
        .create_conversation(Some(&project.id), title)
        .map_err(failed)?
        .id;
    let started = harness
        .ensure_conversation_session(&conversation)
        .map_err(failed)
        .and_then(|_| prepare(&conversation))
        .and_then(|()| apply_project_defaults(harness, &project, &conversation).map_err(failed));
    if let Err(message) = started {
        // The user is told what went wrong; an empty conversation left over does no harm.
        let _ = harness.delete_conversation(&conversation);
        return Err(message);
    }
    Ok(conversation)
}

/// The description of `task` and what is still open in it, as the user would write it down.
fn task_prompt(task: &ProductTask) -> String {
    let description = task.description.as_deref().unwrap_or_default().trim();
    let open: String = task
        .completion_criteria
        .iter()
        .filter(|criterion| criterion.checked_at.is_none() && !criterion.text.trim().is_empty())
        .map(|criterion| format!("\n- {}", criterion.text.trim()))
        .collect();
    let criteria = if open.is_empty() {
        open
    } else {
        format!("完成条件：{open}")
    };
    [description, &criteria]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn link(
    service: &ProductService,
    conversation: &ConversationId,
    task: &TaskId,
) -> Result<(), String> {
    let command = ProductCommand::ChangeTask {
        id: task.clone(),
        change: TaskChange::LinkConversation(conversation.clone()),
    };
    user_command()
        .map_err(CommandError::from)
        .and_then(|meta| service.execute(&meta, &command))
        .map(|_| ())
        .map_err(|error| link_refusal(&error))
}

impl LiliaDesktopApp {
    /// Starts to follow the event log. Once for all windows, and without keeping the home open.
    pub(super) fn follow_tasks(&mut self) {
        if std::mem::replace(&mut self.project_page.following, true) {
            return;
        }
        let service = Arc::clone(self.harness_read().product_service());
        let tell = self.tasks.all_windows();
        self.harness_read()
            .automation_service()
            .set_listener(Some(Arc::new(move || {
                tell(&|| ProjectPageMsg::RunsChanged.into());
            })));
        let tell = self.tasks.all_windows();
        std::thread::spawn(move || {
            // Without a cursor the whole log is read, which only means more reloads.
            let cursor = service.cursor().unwrap_or(ProductEventSequence::ORIGIN);
            let mut subscription = service.subscribe(cursor);
            drop(service);
            tell(&|| ProjectPageMsg::Reload.into());
            while let Some(news) = subscription.next() {
                let Ok(news) = news else { continue };
                let memory = ProductEntityKind::Memory.as_str();
                if news.events.iter().any(|event| event.entity == memory) {
                    tell(&|| MemoryMsg::Changed.into());
                }
                if let Some(changed) = changed_by(news.events) {
                    tell(&|| ProjectPageMsg::Changed(changed.clone()).into());
                }
            }
        });
    }

    pub(super) fn handle_project_page_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: ProjectPageMsg,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let page = store.project_page();
        match message {
            ProjectPageMsg::Open(project_id) => {
                self.show_project_page(window_id, store, project_id, None);
                self.sync_breadcrumb(window_id, cx)?;
                self.load_tasks(window_id, cx, context)?;
                self.load_automations(window_id, cx, context)?;
            }
            ProjectPageMsg::Reload => {
                // The memories of a deleted project moved along with its tasks.
                self.refresh_memories(window_id, cx, context)?;
                self.load_tasks(window_id, cx, context)?;
                self.load_automations(window_id, cx, context)?;
            }
            ProjectPageMsg::Loaded(loaded) => {
                self.show_loaded_tasks(window_id, cx, store, *loaded)?;
                self.follow_history(window_id, cx, context, store)?;
                self.look_for_newer_code(window_id, cx, context, store)?;
                self.refresh_overview(window_id, cx, context, store)?;
                self.refresh_outputs(window_id, cx, context)?;
            }
            ProjectPageMsg::LoadFailed => {
                let project = page.project_id().get_untracked();
                page.assets().failed_projects().update(|failed| {
                    failed.insert(project.clone());
                });
                page.failed_projects().update(|failed| {
                    failed.insert(project);
                });
            }
            ProjectPageMsg::Changed(changed) => {
                page.changed_by_agent().update(|by_agent| {
                    for (id, agent) in changed {
                        if agent {
                            by_agent.insert(id);
                        } else {
                            by_agent.remove(&id);
                        }
                    }
                });
                self.refresh_automation_scheduler();
                self.load_tasks(window_id, cx, context)?;
                let selected = page.selected().get_untracked();
                self.read_agents(window_id, cx, context, store, &selected)?;
            }
            ProjectPageMsg::Select(id) => page.selected().set(id),
            ProjectPageMsg::Change { task_id, change } => {
                if let Some(seen) = task_untracked(store, &task_id) {
                    self.change_task(window_id, cx, context, seen, Edit::Change(change), None)?;
                }
            }
            ProjectPageMsg::RemoveTag { task_id, tag } => {
                if let Some(seen) = task_untracked(store, &task_id) {
                    self.change_task(window_id, cx, context, seen, Edit::RemoveTag(tag), None)?;
                }
            }
            ProjectPageMsg::AddDependency {
                task_id,
                dependency,
            } => {
                if let Some(seen) = task_untracked(store, &task_id) {
                    let edit = Edit::AddDependency(dependency);
                    self.change_task(window_id, cx, context, seen, edit, None)?;
                }
            }
            ProjectPageMsg::RemoveDependency {
                task_id,
                dependency,
            } => {
                if let Some(seen) = task_untracked(store, &task_id) {
                    let edit = Edit::RemoveDependency(dependency);
                    self.change_task(window_id, cx, context, seen, edit, None)?;
                }
            }
            ProjectPageMsg::JoinMilestone { task_id, milestone } => {
                if let Some(seen) = task_untracked(store, &task_id) {
                    let edit = Edit::JoinMilestone(milestone);
                    self.change_task(window_id, cx, context, seen, edit, None)?;
                }
            }
            ProjectPageMsg::LeaveMilestone { task_id, milestone } => {
                if let Some(seen) = task_untracked(store, &task_id) {
                    let edit = Edit::LeaveMilestone(milestone);
                    self.change_task(window_id, cx, context, seen, edit, None)?;
                }
            }
            ProjectPageMsg::ChoosePrinciple {
                task_id,
                principle,
                chosen,
            } => {
                if let Some(seen) = task_untracked(store, &task_id) {
                    let edit = if chosen {
                        Edit::AddPrinciple(principle)
                    } else {
                        Edit::RemovePrinciple(principle)
                    };
                    self.change_task(window_id, cx, context, seen, edit, None)?;
                }
            }
            ProjectPageMsg::Asset(message) => {
                self.handle_asset_message(window_id, cx, context, store, message)?
            }
            ProjectPageMsg::Milestone(message) => {
                self.handle_milestone_message(window_id, cx, context, store, message)?
            }
            ProjectPageMsg::Automation(message) => {
                self.handle_automation_message(window_id, cx, context, store, message)?
            }
            ProjectPageMsg::Opened(task_id) => {
                self.see_ready(window_id, cx, context, store, &task_id)?;
                self.read_agents(window_id, cx, context, store, &task_id)?;
                self.refresh_outputs(window_id, cx, context)?;
            }
            ProjectPageMsg::AgentsRead(agents) => {
                if agents.task == page.selected().get_untracked() {
                    page.agents().set(*agents);
                }
            }
            ProjectPageMsg::OpenTask(task_id) => {
                let Some(task) = task_untracked(store, &task_id) else {
                    // Before the tasks were read, it is only unknown.
                    if page.loaded().get_untracked() {
                        self.show_toast(store, "error", GONE);
                        cx.flush_reactive()?;
                    }
                    return Ok(());
                };
                let project = task.project_id.as_str().to_owned();
                self.show_project_page(window_id, store, project, Some(task_id.clone()));
                self.sync_breadcrumb(window_id, cx)?;
                self.see_ready(window_id, cx, context, store, &task_id)?;
            }
            ProjectPageMsg::LeaveTask(task_id) => {
                self.save_typed(window_id, cx, context, store, &task_id)?
            }
            ProjectPageMsg::SaveEdits(task_id) => {
                edit_draft(store, &task_id, |draft| draft.unsaved = false);
                self.save_typed(window_id, cx, context, store, &task_id)?
            }
            ProjectPageMsg::Save { task_id, field } => {
                self.save_field(window_id, cx, context, store, &task_id, field)?
            }
            ProjectPageMsg::ChangeDone(done) => {
                self.read_agents(window_id, cx, context, store, &done.task_id)?;
                self.show_task_change(store, *done);
                self.load_tasks(window_id, cx, context)?;
            }
            ProjectPageMsg::KeepEdits(task_id) => {
                self.keep_edits(window_id, cx, context, store, &task_id)?
            }
            ProjectPageMsg::DropEdits(task_id) => {
                let deleted = task_untracked(store, &task_id).is_none();
                edit_draft(store, &task_id, |draft| {
                    let mut kept = crate::store::TaskDraft::of(&draft.base);
                    if !deleted && !draft.unsaved {
                        kept.new_criterion = draft.new_criterion.take();
                        kept.new_tag = draft.new_tag.take();
                    }
                    *draft = kept;
                });
                rebase_draft(store, &task_id);
                if deleted && page.selected().get_untracked() == task_id {
                    page.selected().set(String::new());
                }
            }
            ProjectPageMsg::Archive(task_id) => {
                let Some(task) = task_untracked(store, &task_id) else {
                    return Ok(());
                };
                let message = (!task.archived)
                    .then(|| archive_message(&task, &page.tasks().get_untracked()))
                    .flatten();
                match message {
                    Some(message) => self.request_confirm(
                        window_id,
                        cx,
                        PendingConfirmAction::ArchiveTask { task_id, message },
                    )?,
                    None => {
                        let change = Edit::Change(TaskChange::SetArchived(!task.archived));
                        self.change_task(window_id, cx, context, task, change, None)?
                    }
                }
            }
            ProjectPageMsg::Delete(task_id) => {
                if let Some(task) = task_untracked(store, &task_id) {
                    let message = delete_message(&task, &page.tasks().get_untracked());
                    self.request_confirm(
                        window_id,
                        cx,
                        PendingConfirmAction::DeleteTask { task_id, message },
                    )?;
                }
            }
            ProjectPageMsg::OpenNewTask => page.new_task_open().set(true),
            ProjectPageMsg::HideNewTask => page.new_task_open().set(false),
            ProjectPageMsg::CancelNewTask => {
                page.new_task_open().set(false);
                if !page.new_task().creating().get_untracked() {
                    page.new_task().set(NewTaskDraft::default());
                }
            }
            ProjectPageMsg::CreateTask { start_conversation } => {
                let draft = page.new_task().get_untracked();
                if draft.creating || draft.title.trim().is_empty() {
                    return Ok(());
                }
                let project = ProjectId::new(page.project_id().get_untracked())
                    .map_err(HarnessError::from)?;
                let mut task = NewTask::new(project, draft.title);
                task.description = Some(draft.description);
                task.priority = draft.priority;
                task.tags = draft.tags;
                page.new_task().creating().set(true);
                let from = NewTaskFrom::Dialog { start_conversation };
                self.create_task(window_id, cx, context, task, from)?;
            }
            ProjectPageMsg::TaskCreated { task, from } => {
                let from_dialog = from != NewTaskFrom::Conversation;
                if from_dialog {
                    page.new_task().creating().set(false);
                }
                let Some(task) = task else {
                    return Ok(());
                };
                let hidden = from_dialog && !page.new_task_open().get_untracked();
                if from_dialog {
                    page.new_task_open().set(false);
                    page.new_task().set(NewTaskDraft::default());
                }
                let id = task.id.as_str().to_owned();
                let project = task.project_id.as_str().to_owned();
                let created = format!("已创建任务“{}”", task.title);
                page.tasks().update(|tasks| {
                    if !tasks.iter().any(|other| other.id == task.id) {
                        tasks.push(*task);
                    }
                });
                let start_conversation = NewTaskFrom::Dialog {
                    start_conversation: true,
                };
                if from == start_conversation {
                    page.selected().set(id.clone());
                    self.start_task_conversation(window_id, cx, context, store, &id)?;
                } else if hidden {
                    // The user went on to something else meanwhile.
                    self.show_toast(store, "success", created);
                } else {
                    self.show_project_page(window_id, store, project, Some(id));
                    self.sync_breadcrumb(window_id, cx)?;
                }
                self.load_tasks(window_id, cx, context)?;
            }
            ProjectPageMsg::StartConversation(task_id) => {
                if waits_for_others(store, &task_id) {
                    page.start_early_flow().set(false);
                    page.start_early().set(Some(task_id));
                } else {
                    self.start_task_conversation(window_id, cx, context, store, &task_id)?
                }
            }
            ProjectPageMsg::StartFlow(task_id) => {
                if waits_for_others(store, &task_id) {
                    page.start_early_flow().set(true);
                    page.start_early().set(Some(task_id));
                } else {
                    self.start_task_flow(window_id, cx, context, store, &task_id)?
                }
            }
            ProjectPageMsg::StartAnyway(task_id) => {
                page.start_early().set(None);
                if page.start_early_flow().get_untracked() {
                    self.start_task_flow(window_id, cx, context, store, &task_id)?
                } else {
                    self.start_task_conversation(window_id, cx, context, store, &task_id)?
                }
            }
            ProjectPageMsg::FlowStarted { task_id, run_id } => {
                page.starting().update(|tasks| {
                    tasks.remove(&task_id);
                });
                if let Some(run) = run_id {
                    if page.selected().get_untracked() == task_id {
                        show_project_view(store, ProjectPageView::Automations);
                        show_run(store, run.clone());
                    }
                    self.go_on_with_run(window_id, cx, context, store, run)?;
                    self.load_automations(window_id, cx, context)?;
                }
            }
            ProjectPageMsg::ConversationStarted {
                project_id,
                conversation_id,
                prompt,
            } => {
                store.shell().active_tab().set(WorkbenchTab::Conversation);
                self.activate_created_conversation(window_id, cx, &project_id, &conversation_id)?;
                let draft = store.conversation().composer().draft_prompt();
                if draft.get_untracked().trim().is_empty() {
                    self.set_active_draft_prompt(window_id, cx, prompt);
                }
                self.persist_workspace_layout_prefs(window_id);
                self.sync_breadcrumb(window_id, cx)?;
                self.load_tasks(window_id, cx, context)?;
                cx.flush_reactive()?;
                self.focus_composer(window_id, cx);
            }
            ProjectPageMsg::TaskFromConversation(conversation_id) => {
                let conversations = store.shell().conversations().get_untracked();
                let Some(row) = conversations.iter().find(|row| row.id == conversation_id) else {
                    return Ok(());
                };
                let project = ProjectId::new(&row.project_id).map_err(HarnessError::from)?;
                let mut task = NewTask::new(project, row.title.clone());
                task.conversation =
                    Some(ConversationId::new(conversation_id).map_err(HarnessError::from)?);
                self.create_task(window_id, cx, context, task, NewTaskFrom::Conversation)?;
            }
            ProjectPageMsg::LinkConversation {
                conversation_id,
                task_id,
            } => {
                if let Some(task) = task_untracked(store, &task_id) {
                    let conversation =
                        ConversationId::new(conversation_id).map_err(HarnessError::from)?;
                    let change = Edit::Change(TaskChange::LinkConversation(conversation));
                    self.change_task(window_id, cx, context, task, change, None)?;
                }
            }
            ProjectPageMsg::OpenStatus(status) => {
                clear_filters(store);
                page.selected().set(String::new());
                page.list_start().set(Some(status));
                show_project_view(store, ProjectPageView::Tasks);
            }
            ProjectPageMsg::RefreshOverview => {
                self.refresh_overview(window_id, cx, context, store)?
            }
            ProjectPageMsg::RunsChanged => {
                self.refresh_automation_scheduler();
                self.load_automations(window_id, cx, context)?;
                self.refresh_overview(window_id, cx, context, store)?;
            }
            ProjectPageMsg::OpenRun(id) => self.open_run(window_id, cx, store, &id)?,
            ProjectPageMsg::OverviewRead(answer) => page
                .overview()
                .update(|shown| Answer::replace(shown, *answer)),
            ProjectPageMsg::SetUsageRange(range) => {
                page.usage_range().set(range);
                self.read_usage(window_id, cx, context, store)?;
            }
            ProjectPageMsg::UsageRead(answer) => {
                page.usage().update(|shown| Answer::replace(shown, *answer))
            }
            ProjectPageMsg::WindowFocused => {}
            ProjectPageMsg::FailureSeen => {
                self.tell_other_windows(window_id, || ProjectPageMsg::RefreshOverview.into());
                self.refresh_overview(window_id, cx, context, store)?;
            }
            ProjectPageMsg::Refused(message) => self.show_toast(store, "error", message),
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn show_project_page(
        &mut self,
        window_id: WindowId,
        store: Store<WorkbenchStore>,
        project_id: String,
        selected: Option<String>,
    ) {
        let page = store.project_page();
        let another = page.project_id().get_untracked() != project_id;
        if another {
            clear_filters(store);
            page.selected_milestone().set(String::new());
            show_run(store, String::new());
            show_asset(store, String::new());
            page.new_task().tags().set(Vec::new());
        }
        if another || selected.is_some() {
            page.selected().set(selected.clone().unwrap_or_default());
        }
        page.project_id().set(project_id);
        if selected.is_some() {
            show_project_view(store, ProjectPageView::Tasks);
        }
        store.shell().active_tab().set(WorkbenchTab::Tasks);
        self.persist_workspace_layout_prefs(window_id);
    }

    pub(super) fn load_tasks(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let harness = self.harness_arc();
        let own = self.project_page.own.clone();
        let task = Task::new(
            window_id,
            TaskKey::window(window_id, "tasks.load"),
            Policy::ReplacePrevious,
            move |_| {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                match load(harness.product_service(), &harness) {
                    Ok(mut loaded) => {
                        loaded.own = own.of(window_id);
                        TaskOutcome::done(ProjectPageMsg::Loaded(Box::new(loaded)))
                    }
                    Err(_) => TaskOutcome::done(ProjectPageMsg::LoadFailed),
                }
            },
        );
        self.run_task(cx, context, task)
    }

    fn show_loaded_tasks(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        mut loaded: TasksLoaded,
    ) -> Result<(), DesktopError> {
        let page = store.project_page();
        let shown = page.tasks().get_untracked();
        for task in &mut loaded.tasks {
            // The result of a change can arrive before a read that started earlier.
            if let Some(newer) = shown
                .iter()
                .find(|other| other.id == task.id && other.revision > task.revision)
            {
                *task = newer.clone();
            }
        }
        let kept = shown
            .into_iter()
            .filter(|task| loaded.failed_projects.contains(task.project_id.as_str()));
        loaded.tasks.extend(kept);
        show_loaded_milestones(store, &mut loaded);
        show_loaded_assets(store, &mut loaded);
        let ids: Vec<String> = page
            .drafts()
            .with(|drafts| drafts.keys().cloned().collect());
        page.tasks().set(loaded.tasks);
        page.failed_projects().set(loaded.failed_projects);
        page.unreadable().set(loaded.unreadable);
        page.conversation_tasks().set(loaded.conversation_tasks);
        page.loaded().set(true);
        settle_milestones(store, &loaded.own);
        for id in ids {
            settle_draft(store, &id, &loaded.own);
        }
        let selected = page.selected().get_untracked();
        if !selected.is_empty()
            && task_untracked(store, &selected).is_none()
            && !page.drafts().with(|drafts| drafts.contains_key(&selected))
        {
            page.selected().set(String::new());
        }
        let shell = store.shell();
        if loaded.projects.contains(&page.project_id().get_untracked())
            || shell.active_tab().get_untracked() != WorkbenchTab::Tasks
        {
            return Ok(());
        }
        // The project was deleted, here or in another window.
        shell.active_tab().set(WorkbenchTab::Conversation);
        self.sync_breadcrumb(window_id, cx)
    }

    /// Tells every window, because deleting a project moves tasks without an event for each.
    pub(super) fn tasks_moved(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.tell_other_windows(window_id, || ProjectPageMsg::Reload.into());
        self.refresh_memories(window_id, cx, None)?;
        self.load_tasks(window_id, cx, None)
    }

    pub(super) fn change_task_by_id(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        change: TaskChange,
    ) -> Result<(), DesktopError> {
        let store = self.windows.get(&window_id).map(|session| session.store);
        match store.and_then(|store| task_untracked(store, task_id)) {
            Some(task) => self.change_task(window_id, cx, None, task, Edit::Change(change), None),
            None => Ok(()),
        }
    }

    fn change_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        seen: ProductTask,
        edit: Edit,
        typed: Option<(TaskField, String)>,
    ) -> Result<(), DesktopError> {
        let saving = typed.clone().map(|(field, text)| {
            self.project_page.saves += 1;
            let slot = (window_id, seen.id.as_str().to_owned(), field);
            let save = self.project_page.saves;
            self.project_page.saving.insert(slot.clone(), (save, text));
            (slot, save)
        });
        let harness = self.harness_arc();
        let log = self.project_page.own.clone();
        // The project's own queue, so that closing the window does not lose the change.
        let key = TaskKey::project(seen.project_id.as_str(), "tasks.change");
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let service = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                Arc::clone(harness.product_service())
            };
            let (before, change, result) = log.apply(window_id, &service, seen, &edit);
            TaskOutcome::done(ProjectPageMsg::ChangeDone(Box::new(TaskChangeDone {
                task_id: before.id.as_str().to_owned(),
                change,
                typed,
                own: log.of(window_id),
                before: Box::new(before),
                result,
            })))
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            let Some((slot, save)) = saving else {
                return;
            };
            let saving = &mut app.project_page.saving;
            if saving.get(&slot).is_some_and(|(last, _)| *last == save) {
                saving.remove(&slot);
            }
            if !shown && let Some(session) = app.windows.get(&window_id) {
                edit_draft(session.store, &slot.1, |draft| draft.unsaved = true);
            }
        })
    }

    /// Runs a change of the page, for which a closing window waits.
    pub(super) fn run_change(
        &mut self,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        window_id: WindowId,
        work: Task,
        after: impl FnOnce(&mut Self, bool) + Send + 'static,
    ) -> Result<(), DesktopError> {
        *self.project_page.running.entry(window_id).or_default() += 1;
        let work = work.after(move |app, shown| {
            if let Some(running) = app.project_page.running.get_mut(&window_id) {
                *running = running.saturating_sub(1);
            }
            after(app, shown);
        });
        self.run_task(cx, context, work)
    }

    fn save_field(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        task_id: &str,
        field: TaskField,
    ) -> Result<(), DesktopError> {
        let drafts = store.project_page().drafts().get_untracked();
        let (Some(draft), Some(current)) = (drafts.get(task_id), task_untracked(store, task_id))
        else {
            return Ok(());
        };
        let Some(typed) = draft.text(&field).map(|text| text.trim().to_owned()) else {
            return Ok(());
        };
        let slot = (window_id, task_id.to_owned(), field.clone());
        let sent = self.project_page.saving.get(&slot);
        if sent.is_some_and(|(_, text)| *text == typed) {
            return Ok(());
        }
        let change = match sent {
            // The task does not say yet what it will when this one's turn comes.
            Some(_) => draft.change_to(&field, &current),
            None => draft.change_for(&field, &current),
        };
        let Some(change) = change else {
            edit_draft(store, task_id, |draft| draft.set_text(&field, None));
            rebase_draft(store, task_id);
            return Ok(());
        };
        let edit = match field {
            TaskField::NewTag => Edit::AddTag(typed.clone()),
            TaskField::NewCriterion => Edit::AddCriterion(typed.clone()),
            _ => Edit::Change(change),
        };
        let seen = if edit.fits_any_version() {
            current
        } else if draft.conflicts_with(&current) {
            // The user decides first.
            return Ok(());
        } else {
            draft.base.clone()
        };
        self.change_task(window_id, cx, context, seen, edit, Some((field, typed)))
    }

    /// Saves what was typed for a task, except what already failed or needs a decision.
    fn save_typed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let drafts = store.project_page().drafts().get_untracked();
        let Some(draft) = drafts.get(task_id).filter(|draft| !draft.unsaved) else {
            return Ok(());
        };
        for field in draft.typed() {
            self.save_field(window_id, cx, context, store, task_id, field)?;
        }
        Ok(())
    }

    pub(super) fn save_all_typed(&mut self, window_id: WindowId, cx: &mut AppContext) {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return;
        };
        let drafts = store.project_page().drafts().get_untracked();
        for task_id in drafts.keys() {
            if let Err(error) = self.save_typed(window_id, cx, None, store, task_id) {
                self.record_error_status(window_id, cx, &error);
            }
        }
        self.save_all_typed_milestones(window_id, cx, store);
    }

    /// Whether the window has to stay until its changes are done. It then goes on closing by
    /// itself.
    pub(super) fn waits_to_close(&mut self, window_id: WindowId, how: Closing) -> bool {
        let page = &mut self.project_page;
        let since = page.closing.get(&window_id).map(|(_, since)| *since);
        let since = since.unwrap_or_else(Instant::now);
        let running = page.running.get(&window_id).is_some_and(|count| *count > 0);
        let wait = running && since.elapsed() < CLOSING_PATIENCE;
        if wait {
            page.closing.insert(window_id, (how, since));
        } else {
            page.closing.remove(&window_id);
        }
        wait
    }

    pub(super) fn show_saving(&mut self, window_id: WindowId, cx: &mut AppContext) {
        if let Some(session) = self.windows.get(&window_id) {
            self.show_toast(session.store, "info", "正在保存…");
            let _ = self.sync_window_toast(window_id, cx);
        }
    }

    /// How the window goes on closing, now that nothing is on its way any more.
    pub(super) fn ready_to_close(&mut self, window_id: WindowId) -> Option<Closing> {
        let page = &mut self.project_page;
        if page.running.get(&window_id).is_some_and(|count| *count > 0) {
            return None;
        }
        page.closing.remove(&window_id).map(|(how, _)| how)
    }

    pub(super) fn forget_project_page(&mut self, window_id: WindowId) {
        let page = &mut self.project_page;
        page.running.remove(&window_id);
        page.closing.remove(&window_id);
        page.looks.forget(window_id);
        page.saving.retain(|(window, ..), _| *window != window_id);
        page.saving_milestones
            .retain(|(window, ..), _| *window != window_id);
    }

    fn keep_edits(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(current) = task_untracked(store, task_id) else {
            return Ok(());
        };
        let mut changes = Vec::new();
        edit_draft(store, task_id, |draft| {
            draft.rebase(&current);
            changes = draft.changes(&current);
            draft.refused.clear();
        });
        for (change, field) in changes {
            match field {
                Some(field) => self.save_field(window_id, cx, context, store, task_id, field)?,
                None => {
                    let edit = Edit::Change(change);
                    self.change_task(window_id, cx, context, current.clone(), edit, None)?
                }
            }
        }
        Ok(())
    }

    fn show_task_change(&mut self, store: Store<WorkbenchStore>, done: TaskChangeDone) {
        let page = store.project_page();
        let id = done.task_id.as_str();
        if !matches!(done.result, TaskChangeResult::Saved(_)) {
            page.refusals().update(|count| *count += 1);
        }
        match done.result {
            TaskChangeResult::Saved(task) => {
                if let Some((field, saved)) = &done.typed {
                    edit_draft(store, id, |draft| {
                        if draft.text(field).is_some_and(|text| text.trim() == saved) {
                            draft.set_text(field, None);
                        }
                    });
                }
                match &done.change {
                    Some(TaskChange::LinkConversation(conversation)) => {
                        page.conversation_tasks().update(|links| {
                            links.insert(conversation.as_str().to_owned(), id.to_owned());
                        });
                        self.show_toast(store, "success", format!("已关联到“{}”", task.title));
                    }
                    Some(TaskChange::UnlinkConversation(conversation)) => {
                        page.conversation_tasks().update(|links| {
                            links.remove(conversation.as_str());
                        });
                        self.show_toast(store, "success", "已取消关联");
                    }
                    Some(TaskChange::SetStatus {
                        status: ProductTaskStatus::InProgress | ProductTaskStatus::Done,
                        ..
                    }) if task.status != done.before.status => {
                        let tasks = page.tasks().get_untracked();
                        let open = readiness(&task, &tasks).waiting_for.len();
                        if open > 0 {
                            let warning = format!("“{}”还有 {open} 个依赖没有完成", task.title);
                            self.show_toast(store, "warning", warning);
                        }
                    }
                    _ => {}
                }
                edit_draft(store, id, |draft| draft.follow(&done.before, &task));
                put_task(store, *task);
                settle_draft(store, id, &done.own);
            }
            TaskChangeResult::Deleted => {
                page.tasks()
                    .update(|tasks| tasks.retain(|task| task.id.as_str() != id));
                page.drafts().update(|drafts| {
                    drafts.remove(id);
                });
                if page.selected().get_untracked() == id {
                    page.selected().set(String::new());
                }
                self.show_toast(store, "success", "已删除任务");
            }
            TaskChangeResult::Late(current) => {
                if let Some(change) = done.change.filter(|_| done.typed.is_none()) {
                    page.drafts().update(|drafts| {
                        let draft = drafts
                            .entry(id.to_owned())
                            .or_insert_with(|| crate::store::TaskDraft::of(&done.before));
                        if !draft.refused.contains(&change) {
                            draft.refused.push(change);
                        }
                    });
                }
                put_task(store, *current);
            }
            TaskChangeResult::Refused(message) => {
                if done.typed.is_some() {
                    edit_draft(store, id, |draft| draft.unsaved = true);
                }
                self.show_toast(store, "error", message)
            }
        }
    }

    fn create_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task: NewTask,
        from: NewTaskFrom,
    ) -> Result<(), DesktopError> {
        let harness = self.harness_arc();
        let key = TaskKey::project(task.project_id.as_str(), "tasks.change");
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let service = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                Arc::clone(harness.product_service())
            };
            let linked = task.conversation.is_some();
            let created = user_command()
                .map_err(CommandError::from)
                .and_then(|meta| service.execute(&meta, &ProductCommand::CreateTask(task)));
            let (task, refused) = match created {
                Ok(outcome) => (outcome.task().cloned().map(Box::new), None),
                Err(error) if linked => (None, Some(link_refusal(&error))),
                Err(CommandError::Product(ProductError::InvalidState { .. })) => {
                    (None, Some(String::from("项目已归档，不能新建任务")))
                }
                Err(_) => (None, Some(String::from("没有创建成功，请重试"))),
            };
            let outcome = TaskOutcome::done(ProjectPageMsg::TaskCreated { task, from });
            match refused {
                Some(message) => outcome.with(ProjectPageMsg::Refused(message)),
                None => outcome,
            }
        });
        self.run_change(cx, context, window_id, work, move |app, shown| {
            if !shown
                && from != NewTaskFrom::Conversation
                && let Some(session) = app.windows.get(&window_id)
            {
                session
                    .store
                    .project_page()
                    .new_task()
                    .creating()
                    .set(false);
            }
        })
    }

    /// Remembers that the user knows the task can start. If that fails they are told again.
    fn see_ready(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let tasks = store.project_page().tasks().get_untracked();
        let Some(task) = tasks.iter().find(|task| task.id.as_str() == task_id) else {
            return Ok(());
        };
        if !task.ready_notice || !readiness(task, &tasks).can_start {
            return Ok(());
        }
        let id = task.id.clone();
        let harness = self.harness_arc();
        let key = TaskKey::project(task.project_id.as_str(), "tasks.change");
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            let service = {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                Arc::clone(harness.product_service())
            };
            let change = TaskChange::SeeReady;
            if let Ok(meta) = user_command() {
                let _ = service.execute(&meta, &ProductCommand::ChangeTask { id, change });
            }
            TaskOutcome::done(ProjectPageMsg::Reload)
        });
        self.run_task(cx, context, work)
    }

    fn start_task_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(task) = task_untracked(store, task_id) else {
            return Ok(());
        };
        self.open_new_conversation(window_id, cx, context, store, task_id, move |harness| {
            let conversation = start_conversation(harness, &task)?;
            Ok((task.project_id.clone(), conversation, task_prompt(&task)))
        })
    }

    /// Starts the built-in workflow for a task.
    fn start_task_flow(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(task) = task_untracked(store, task_id) else {
            return Ok(());
        };
        let starting = store.project_page().starting();
        let task_id = task_id.to_owned();
        if starting.with(|tasks| tasks.contains(&task_id)) {
            return Ok(());
        }
        starting.update(|tasks| {
            tasks.insert(task_id.clone());
        });
        let executor = self.harness_read().turn_executor();
        let limit = self.harness_read().flow_cost_limit_cents();
        let service = Arc::clone(self.harness_read().product_service());
        let key = TaskKey::window(window_id, "tasks.start_flow");
        let work = Task::new(window_id, key, Policy::Queue, move |_| {
            match executor.start_task_flow(&task.id, limit) {
                Ok(run) => {
                    forgo_ready_notice(&service, &task.id);
                    let run_id = Some(run.id.as_str().to_owned());
                    TaskOutcome::done(ProjectPageMsg::FlowStarted { task_id, run_id })
                }
                Err(error) => {
                    let failed = "没有开始成功，请重试";
                    let message = automations::refusal(&error, failed);
                    let run_id = None;
                    TaskOutcome::done(ProjectPageMsg::Refused(message))
                        .with(ProjectPageMsg::FlowStarted { task_id, run_id })
                }
            }
        });
        self.run_task(cx, context, work)
    }

    /// Reads who has which role in a task, if it is the one that is shown.
    fn read_agents(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        if task_id.is_empty() || store.project_page().selected().get_untracked() != task_id {
            return Ok(());
        }
        let id = TaskId::new(task_id).map_err(HarnessError::from)?;
        let executor = self.harness_read().turn_executor();
        let key = TaskKey::window(window_id, "tasks.agents");
        let work = Task::new(
            window_id,
            key,
            Policy::ReplacePrevious,
            move |_| match executor.task_agents(&id) {
                Ok(agents) => {
                    let task = id.as_str().to_owned();
                    let agents = Box::new(TaskAgents { task, agents });
                    TaskOutcome::done(ProjectPageMsg::AgentsRead(agents))
                }
                Err(_) => TaskOutcome::default(),
            },
        );
        self.run_task(cx, context, work)
    }

    /// Opens the conversation that `create` makes for a task or milestone, one at a time for each.
    /// Besides it `create` returns its project and what to put into its composer.
    fn open_new_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        store: Store<WorkbenchStore>,
        id: &str,
        create: impl FnOnce(&LiliaHarnessRuntime) -> Result<(ProjectId, ConversationId, String), String>
        + Send
        + 'static,
    ) -> Result<(), DesktopError> {
        let id = id.to_owned();
        let starting = store.project_page().starting();
        if starting.with(|tasks| tasks.contains(&id)) {
            return Ok(());
        }
        starting.update(|tasks| {
            tasks.insert(id.clone());
        });
        let harness = self.harness_arc();
        // In order, so that the conversation started last is the one that stays open.
        let work = Task::new(
            window_id,
            TaskKey::window(window_id, "tasks.start_conversation"),
            Policy::Queue,
            move |_| {
                let harness = harness.read().unwrap_or_else(PoisonError::into_inner);
                TaskOutcome::done(match create(&harness) {
                    Ok((project, conversation, prompt)) => ProjectPageMsg::ConversationStarted {
                        project_id: project.as_str().to_owned(),
                        conversation_id: conversation.as_str().to_owned(),
                        prompt,
                    },
                    Err(message) => ProjectPageMsg::Refused(message),
                })
            },
        );
        self.run_change(cx, context, window_id, work, move |app, _| {
            if let Some(session) = app.windows.get(&window_id) {
                session.store.project_page().starting().update(|tasks| {
                    tasks.remove(&id);
                });
            }
        })
    }
}

fn clear_filters(store: Store<WorkbenchStore>) {
    let page = store.project_page();
    page.search().set(String::new());
    page.priority_filter().set(None);
    page.tag_filter().set(None);
    page.milestone_filter().set(None);
}

fn waits_for_others(store: Store<WorkbenchStore>, id: &str) -> bool {
    let tasks = store.project_page().tasks().get_untracked();
    let task = tasks.iter().find(|task| task.id.as_str() == id);
    task.is_some_and(|task| !readiness(task, &tasks).waiting_for.is_empty())
}

fn put_task(store: Store<WorkbenchStore>, task: ProductTask) {
    store.project_page().tasks().update(|tasks| {
        match tasks.iter_mut().find(|other| other.id == task.id) {
            Some(shown) if shown.revision < task.revision => *shown = task,
            Some(_) => {}
            None => tasks.push(task),
        }
    });
}

/// Moves the draft on if only the user changed the task since it was begun.
fn settle_draft(store: Store<WorkbenchStore>, id: &str, own: &OwnChanges) {
    let Some(current) = task_untracked(store, id) else {
        return;
    };
    edit_draft(store, id, |draft| {
        let ours = own
            .get(id)
            .is_some_and(|own| covers(*own, draft.base.revision) && covers(*own, current.revision));
        if ours || !draft.has_edits() || draft.base.revision == current.revision {
            draft.rebase(&current);
        }
    });
}

/// After an edit was given up nothing stands between the draft and the current task.
fn rebase_draft(store: Store<WorkbenchStore>, id: &str) {
    settle_draft(store, id, &OwnChanges::new());
}

#[cfg(test)]
mod tests;
