use std::collections::{BTreeMap, BTreeSet};

use lilia_contracts::{
    MilestoneNote, ProductMilestone, ProductRole, ProductTask, ProductTaskPriority,
    ProductTaskStatus, TaskId,
};
use lilia_harness::{AgentProblem, UsageRange};
use lilia_product::{TaskChange, TaskPatch, allowed_statuses, readiness, waiting_tasks};
use nana_ui::runtime::view::{Store, StorePath, untrack};

use super::{
    AssetDraft, AssetsStore, AssetsStoreStoreFields, AutomationsStore, MemoriesStoreStoreFields,
    MemoryDraft, MilestoneDraft, NewMilestoneDraft, OverviewAnswer, UsageAnswer, WorkbenchStore,
    WorkbenchStoreStoreFields, has_unsaved_automation,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectPageView {
    #[default]
    Overview,
    Tasks,
    Milestones,
    Automations,
    Design,
}

/// The tasks and milestones of all projects, and what the window shows and edits of them.
#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct ProjectPageStore {
    pub project_id: String,
    /// The tab last used in each project.
    pub views: BTreeMap<String, ProjectPageView>,
    pub overview: Option<OverviewAnswer>,
    pub usage_range: UsageRange,
    pub usage: Option<UsageAnswer>,
    pub loaded: bool,
    pub tasks: Vec<ProductTask>,
    /// Those of a project in their order.
    pub milestones: Vec<ProductMilestone>,
    /// The last one of each milestone that has one.
    pub milestone_notes: Vec<MilestoneNote>,
    /// Projects whose tasks could not be read.
    pub failed_projects: BTreeSet<String>,
    /// How many tasks of a project are damaged.
    pub unreadable: BTreeMap<String, usize>,
    /// The task of each linked conversation.
    pub conversation_tasks: BTreeMap<String, String>,
    /// Tasks, milestones and principles whose last known change came from an agent.
    pub changed_by_agent: BTreeSet<String>,
    pub search: String,
    pub priority_filter: Option<ProductTaskPriority>,
    pub tag_filter: Option<String>,
    pub milestone_filter: Option<String>,
    pub selected: String,
    /// The status the task list opens at.
    pub list_start: Option<ProductTaskStatus>,
    pub drafts: BTreeMap<String, TaskDraft>,
    pub selected_milestone: String,
    pub milestone_drafts: BTreeMap<String, MilestoneDraft>,
    /// Tasks and milestones for which a conversation is being created.
    pub starting: BTreeSet<String>,
    /// The task whose open dependencies the user is asked about before starting it.
    pub start_early: Option<String>,
    /// It is to be done by the built-in workflow.
    pub start_early_flow: bool,
    /// Who has which role in the task that is shown.
    pub agents: TaskAgents,
    /// The milestone the user wants to complete although tasks are unfinished.
    pub complete_early: Option<String>,
    /// Counts the changes that did not go through, after which controls show the task again.
    pub refusals: u64,
    pub new_task_open: bool,
    pub new_task: NewTaskDraft,
    pub new_milestone_open: bool,
    pub new_milestone: NewMilestoneDraft,
    pub automations: AutomationsStore,
    pub assets: AssetsStore,
}

/// The agents of the roles of a task. A role without one has the default agent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskAgents {
    pub task: String,
    /// The name of each agent and why it cannot work, if so.
    pub agents: BTreeMap<ProductRole, (String, Option<AgentProblem>)>,
}

#[derive(Clone, Debug, PartialEq, Store)]
pub struct NewTaskDraft {
    pub title: String,
    pub description: String,
    pub priority: ProductTaskPriority,
    pub tags: Vec<String>,
    /// The creation is under way.
    pub creating: bool,
}

impl Default for NewTaskDraft {
    fn default() -> Self {
        Self {
            title: String::new(),
            description: String::new(),
            priority: ProductTaskPriority::Normal,
            tags: Vec::new(),
            creating: false,
        }
    }
}

/// What the user typed or chose for a task and is not saved.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskDraft {
    /// The task as the user saw it.
    pub base: ProductTask,
    pub title: Option<String>,
    pub description: Option<String>,
    pub blocked_reason: Option<String>,
    pub criteria: BTreeMap<String, String>,
    pub new_criterion: Option<String>,
    pub new_tag: Option<String>,
    /// Changes other than text that came too late.
    pub refused: Vec<TaskChange>,
    /// Saving the text failed.
    pub unsaved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TaskField {
    Title,
    Description,
    BlockedReason,
    Criterion(String),
    NewCriterion,
    NewTag,
}

impl NewTaskDraft {
    pub fn has_text(&self) -> bool {
        !self.title.trim().is_empty() || !self.description.trim().is_empty()
    }
}

impl TaskDraft {
    pub fn of(task: &ProductTask) -> Self {
        Self {
            base: task.clone(),
            title: None,
            description: None,
            blocked_reason: None,
            criteria: BTreeMap::new(),
            new_criterion: None,
            new_tag: None,
            refused: Vec::new(),
            unsaved: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.has_edits() && self.new_criterion.is_none() && self.new_tag.is_none()
    }

    /// Whether anything replaces what the task says. A new criterion or tag only adds to it.
    pub fn has_edits(&self) -> bool {
        self.title.is_some()
            || self.description.is_some()
            || self.blocked_reason.is_some()
            || !self.criteria.is_empty()
            || !self.refused.is_empty()
    }

    pub fn conflicts_with(&self, current: &ProductTask) -> bool {
        self.has_edits() && self.base.revision != current.revision
    }

    pub fn text(&self, field: &TaskField) -> Option<&String> {
        match field {
            TaskField::Title => self.title.as_ref(),
            TaskField::Description => self.description.as_ref(),
            TaskField::BlockedReason => self.blocked_reason.as_ref(),
            TaskField::Criterion(id) => self.criteria.get(id),
            TaskField::NewCriterion => self.new_criterion.as_ref(),
            TaskField::NewTag => self.new_tag.as_ref(),
        }
    }

    pub fn set_text(&mut self, field: &TaskField, text: Option<String>) {
        self.unsaved &= text.is_none();
        match field {
            TaskField::Title => self.title = text,
            TaskField::Description => self.description = text,
            TaskField::BlockedReason => self.blocked_reason = text,
            TaskField::Criterion(id) => match text {
                Some(text) => {
                    self.criteria.insert(id.clone(), text);
                }
                None => {
                    self.criteria.remove(id);
                }
            },
            TaskField::NewCriterion => self.new_criterion = text,
            TaskField::NewTag => self.new_tag = text,
        }
    }

    /// The edits now stand on `task`. Text it already says is done.
    pub fn rebase(&mut self, task: &ProductTask) {
        for field in self.text_fields() {
            if self.text(&field).map(|text| text.trim()) == Some(saved_text(task, &field).trim()) {
                self.set_text(&field, None);
            }
        }
        self.base = task.clone();
    }

    /// Leaves out of a conflict what the user changed from `before` to `after` meanwhile.
    pub fn follow(&mut self, before: &ProductTask, after: &ProductTask) {
        fn follow<T: Clone + PartialEq>(base: &mut T, before: &T, after: &T) {
            if before != after {
                *base = after.clone();
            }
        }
        let base = &mut self.base;
        follow(&mut base.title, &before.title, &after.title);
        follow(
            &mut base.description,
            &before.description,
            &after.description,
        );
        follow(&mut base.status, &before.status, &after.status);
        follow(
            &mut base.blocked_reason,
            &before.blocked_reason,
            &after.blocked_reason,
        );
        follow(&mut base.priority, &before.priority, &after.priority);
        follow(&mut base.tags, &before.tags, &after.tags);
        follow(
            &mut base.milestone_id,
            &before.milestone_id,
            &after.milestone_id,
        );
        follow(&mut base.depends_on, &before.depends_on, &after.depends_on);
        follow(
            &mut base.principle_ids,
            &before.principle_ids,
            &after.principle_ids,
        );
        follow(
            &mut base.completion_criteria,
            &before.completion_criteria,
            &after.completion_criteria,
        );
        follow(&mut base.archived, &before.archived, &after.archived);
    }

    /// The fields with text that is not saved.
    pub fn typed(&self) -> Vec<TaskField> {
        [
            TaskField::Title,
            TaskField::Description,
            TaskField::BlockedReason,
        ]
        .into_iter()
        .chain(self.criteria.keys().cloned().map(TaskField::Criterion))
        .chain([TaskField::NewCriterion, TaskField::NewTag])
        .filter(|field| self.text(field).is_some())
        .collect()
    }

    fn text_fields(&self) -> Vec<TaskField> {
        let mut fields = self.typed();
        fields.retain(|field| !matches!(field, TaskField::NewCriterion | TaskField::NewTag));
        fields
    }

    /// The change that saves `field` on top of `current`. `None` if there is nothing to save.
    pub fn change_for(&self, field: &TaskField, current: &ProductTask) -> Option<TaskChange> {
        let text = self.text(field)?.trim();
        if text == saved_text(&self.base, field).trim() {
            return None;
        }
        self.change_to(field, current)
    }

    /// The change that gives `field` the typed text, whatever the task says.
    pub fn change_to(&self, field: &TaskField, current: &ProductTask) -> Option<TaskChange> {
        let text = self.text(field)?.trim();
        let given = (!text.is_empty()).then(|| text.to_owned());
        match field {
            TaskField::Title => Some(TaskChange::Edit(TaskPatch {
                title: Some(given?),
                ..TaskPatch::default()
            })),
            TaskField::Description => Some(TaskChange::Edit(TaskPatch {
                description: Some(given),
                ..TaskPatch::default()
            })),
            TaskField::BlockedReason => Some(TaskChange::SetStatus {
                status: ProductTaskStatus::Blocked,
                blocked_reason: given,
            }),
            TaskField::Criterion(id) => {
                let text = given?;
                let exists = current.completion_criteria.iter().any(|c| &c.id == id);
                Some(if exists {
                    TaskChange::EditCriterion {
                        id: id.clone(),
                        text,
                    }
                } else {
                    TaskChange::AddCriterion { text }
                })
            }
            TaskField::NewCriterion => Some(TaskChange::AddCriterion { text: given? }),
            TaskField::NewTag => {
                let mut tags = current.tags.clone();
                tags.push(given?);
                Some(TaskChange::Edit(TaskPatch {
                    tags: Some(tags),
                    ..TaskPatch::default()
                }))
            }
        }
    }

    /// Everything that replaces something, as changes to `current`.
    pub fn changes(&self, current: &ProductTask) -> Vec<(TaskChange, Option<TaskField>)> {
        let still_applies = |change: &TaskChange| match change {
            TaskChange::SetCriterionChecked { id, .. } | TaskChange::RemoveCriterion { id } => {
                current.completion_criteria.iter().any(|c| &c.id == id)
            }
            _ => true,
        };
        self.refused
            .iter()
            .filter(|change| still_applies(change))
            .map(|change| (change.clone(), None))
            .chain(self.text_fields().into_iter().filter_map(|field| {
                self.change_for(&field, current)
                    .map(|change| (change, Some(field)))
            }))
            .collect()
    }

    fn edited_names(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        for change in &self.refused {
            names.push(match change {
                TaskChange::Edit(patch) if patch.priority.is_some() => "优先级",
                TaskChange::SetStatus { .. } => "状态",
                TaskChange::SetArchived(_) => "归档",
                TaskChange::SetMilestone(_) => "里程碑",
                TaskChange::SetPrinciples(_) => "设计原则",
                TaskChange::SetCriterionChecked { .. } | TaskChange::RemoveCriterion { .. } => {
                    "完成条件"
                }
                _ => "任务",
            });
        }
        names.extend(self.text_fields().iter().map(field_name));
        let mut seen = BTreeSet::new();
        names.retain(|name| seen.insert(*name));
        names
    }

    pub fn unsaved_text(&self) -> String {
        let parts: Vec<String> = self
            .typed()
            .iter()
            .map(|field| match (field, self.text(field)) {
                (TaskField::NewTag, Some(tag)) => format!("新标签“{}”", shortened(tag.trim())),
                _ => field_name(field).to_owned(),
            })
            .collect();
        format!("你对{}的修改还没保存。", parts.join("、"))
    }

    /// What others changed since the user looked, and what of the user is waiting.
    pub fn conflict_text(&self, current: &ProductTask) -> String {
        let (old, new) = (&self.base, current);
        let mut parts = Vec::new();
        if old.title != new.title {
            parts.push(format!("标题改为“{}”", new.title));
        }
        if old.status != new.status {
            parts.push(format!(
                "状态由“{}”改为“{}”",
                status_label(old.status),
                status_label(new.status)
            ));
        }
        if old.priority != new.priority {
            parts.push(format!(
                "优先级由“{}”改为“{}”",
                priority_label(old.priority),
                priority_label(new.priority)
            ));
        }
        if old.archived != new.archived {
            parts.push(String::from(if new.archived {
                "任务已归档"
            } else {
                "任务已取消归档"
            }));
        }
        let changed: Vec<&str> = [
            ("标签", old.tags != new.tags),
            ("说明", old.description != new.description),
            ("里程碑", old.milestone_id != new.milestone_id),
            ("依赖", old.depends_on != new.depends_on),
            ("受阻原因", old.blocked_reason != new.blocked_reason),
            (
                "完成条件",
                old.completion_criteria != new.completion_criteria,
            ),
            ("设计原则", old.principle_ids != new.principle_ids),
        ]
        .into_iter()
        .filter_map(|(name, differs)| differs.then_some(name))
        .collect();
        if !changed.is_empty() {
            parts.push(format!("{}有改动", changed.join("、")));
        }
        if parts.is_empty() {
            parts.push(String::from("内容有更新"));
        }
        format!(
            "{}。你对{}的修改还没保存。",
            parts.join("，"),
            self.edited_names().join("、")
        )
    }
}

fn field_name(field: &TaskField) -> &'static str {
    match field {
        TaskField::Title => "标题",
        TaskField::Description => "说明",
        TaskField::BlockedReason => "受阻原因",
        TaskField::Criterion(_) | TaskField::NewCriterion => "完成条件",
        TaskField::NewTag => "标签",
    }
}

pub fn saved_text(task: &ProductTask, field: &TaskField) -> String {
    match field {
        TaskField::Title => task.title.clone(),
        TaskField::Description => task.description.clone().unwrap_or_default(),
        TaskField::BlockedReason => task.blocked_reason.clone().unwrap_or_default(),
        TaskField::Criterion(id) => task
            .completion_criteria
            .iter()
            .find(|criterion| &criterion.id == id)
            .map(|criterion| criterion.text.clone())
            .unwrap_or_default(),
        TaskField::NewCriterion | TaskField::NewTag => String::new(),
    }
}

pub const fn status_label(status: ProductTaskStatus) -> &'static str {
    match status {
        ProductTaskStatus::Todo => "待开始",
        ProductTaskStatus::InProgress => "进行中",
        ProductTaskStatus::Blocked => "受阻",
        ProductTaskStatus::Done => "已完成",
        ProductTaskStatus::Cancelled => "已取消",
    }
}

pub const fn priority_label(priority: ProductTaskPriority) -> &'static str {
    match priority {
        ProductTaskPriority::Low => "低",
        ProductTaskPriority::Normal => "普通",
        ProductTaskPriority::High => "高",
        ProductTaskPriority::Urgent => "紧急",
    }
}

pub const PRIORITIES: [ProductTaskPriority; 4] = [
    ProductTaskPriority::Urgent,
    ProductTaskPriority::High,
    ProductTaskPriority::Normal,
    ProductTaskPriority::Low,
];

/// Whether anything is left to do.
pub fn is_open(task: &ProductTask) -> bool {
    !task.archived
        && !matches!(
            task.status,
            ProductTaskStatus::Done | ProductTaskStatus::Cancelled
        )
}

pub fn checked_criteria(task: &ProductTask) -> usize {
    let criteria = task.completion_criteria.iter();
    criteria.filter(|c| c.checked_at.is_some()).count()
}

/// All criteria are met but nobody said the task is done.
pub fn can_offer_completion(task: &ProductTask) -> bool {
    !task.completion_criteria.is_empty()
        && checked_criteria(task) == task.completion_criteria.len()
        && !task.archived
        && allowed_statuses(task.status).contains(&ProductTaskStatus::Done)
}

pub fn tags_of<'a>(tasks: impl IntoIterator<Item = &'a ProductTask>) -> Vec<String> {
    let tags: BTreeSet<&String> = tasks.into_iter().flat_map(|task| &task.tags).collect();
    tags.into_iter().cloned().collect()
}

/// Tasks that wait for `task` while it is unfinished.
pub fn waiting_for<'a>(
    task: &ProductTask,
    tasks: &'a [ProductTask],
) -> impl Iterator<Item = &'a ProductTask> {
    tasks
        .iter()
        .filter(move |other| other.depends_on.contains(&task.id) && is_open(other))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TaskChoice {
    pub id: TaskId,
    pub title: String,
    pub status: ProductTaskStatus,
    pub can_choose: bool,
    /// Why it cannot be chosen, or what else choosing it changes.
    pub note: Option<String>,
}

/// The tasks whose title contains `search`, those that can be chosen first.
pub fn dependency_choices(
    task: &ProductTask,
    tasks: &[ProductTask],
    search: &str,
) -> Vec<TaskChoice> {
    let search = search.trim().to_lowercase();
    let waiting = waiting_tasks(&task.id, tasks);
    let mut choices: Vec<TaskChoice> = tasks
        .iter()
        .filter(|other| {
            other.project_id == task.project_id
                && !other.archived
                && other.id != task.id
                && !task.depends_on.contains(&other.id)
                && other.title.to_lowercase().contains(&search)
        })
        .map(|other| TaskChoice {
            id: other.id.clone(),
            title: other.title.clone(),
            status: other.status,
            can_choose: !waiting.contains_key(&other.id),
            note: waiting.get(&other.id).map(|through| match through {
                None => String::from("它在等待当前任务，不能互相依赖"),
                Some(next) => format!(
                    "它要等“{}”，后者在等待当前任务，不能互相依赖",
                    shortened(&next.title)
                ),
            }),
        })
        .collect();
    sort_choices(&mut choices);
    choices
}

pub(super) fn sort_choices(choices: &mut [TaskChoice]) {
    choices.sort_by_key(|choice| {
        let finished = matches!(
            choice.status,
            ProductTaskStatus::Done | ProductTaskStatus::Cancelled
        );
        (!choice.can_choose, finished)
    });
}

const NAMED_TASKS: usize = 3;
const TITLE_CHARS: usize = 20;

pub fn shortened(title: &str) -> String {
    let mut rest = title.chars();
    let start: String = rest.by_ref().take(TITLE_CHARS).collect();
    match rest.next() {
        Some(_) => format!("{}…", start.trim_end()),
        None => start,
    }
}

/// The first few titles, so that what is said about them stays in view.
fn titles<'a>(tasks: impl Iterator<Item = &'a ProductTask>) -> String {
    let named: Vec<String> = tasks
        .map(|task| format!("“{}”", shortened(&task.title)))
        .collect();
    let first = named.iter().take(NAMED_TASKS);
    let first: Vec<&str> = first.map(String::as_str).collect();
    let first = first.join("、");
    if named.len() > NAMED_TASKS {
        format!("{first}等 {} 个任务", named.len())
    } else {
        first
    }
}

pub fn delete_message(task: &ProductTask, tasks: &[ProductTask]) -> String {
    let mut message = format!(
        "确定删除任务“{}”吗？关联的会话会保留。此操作不可撤销。",
        shortened(&task.title)
    );
    if task.status == ProductTaskStatus::Done {
        return message;
    }
    let (start, wait): (Vec<_>, Vec<_>) = waiting_for(task, tasks).partition(|other| {
        other.status == ProductTaskStatus::Todo
            && readiness(other, tasks).waiting_for == [task.id.clone()]
    });
    if !start.is_empty() {
        message.push_str(&format!(
            "\n\n{}原本要等它完成，删除后可以直接开始。",
            titles(start.into_iter())
        ));
    }
    if !wait.is_empty() {
        message.push_str(&format!(
            "\n\n{}依赖它，删除后不再等它完成。",
            titles(wait.into_iter())
        ));
    }
    message
}

/// `None` if nothing is affected.
pub fn archive_message(task: &ProductTask, tasks: &[ProductTask]) -> Option<String> {
    if task.status == ProductTaskStatus::Done {
        return None;
    }
    let waiting = titles(waiting_for(task, tasks));
    (!waiting.is_empty()).then(|| {
        format!(
            "“{}”还没有完成。\n\n归档后，{waiting}仍要等它完成才能开始。",
            shortened(&task.title)
        )
    })
}

fn find_task(store: Store<WorkbenchStore>, id: &str) -> Option<ProductTask> {
    let tasks = store.project_page().tasks();
    tasks.with(|tasks| tasks.iter().find(|task| task.id.as_str() == id).cloned())
}

pub fn project_view(store: Store<WorkbenchStore>) -> ProjectPageView {
    let page = store.project_page();
    let project = page.project_id().get();
    page.views()
        .with(|views| views.get(&project).copied().unwrap_or_default())
}

pub fn show_project_view(store: Store<WorkbenchStore>, view: ProjectPageView) {
    let page = store.project_page();
    let project = page.project_id().get_untracked();
    page.views().update(|views| {
        views.insert(project, view);
    });
}

/// A tag to choose, or none.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TagChoice {
    pub tag: Option<String>,
    /// It is what holds now.
    pub chosen: bool,
}

/// The tags that contain `search`. Without a search all tasks lead them.
pub fn tag_choices(tags: Vec<String>, chosen: Option<&str>, search: &str) -> Vec<TagChoice> {
    let search = search.trim().to_lowercase();
    let all = search.is_empty().then_some(None);
    let found = tags
        .into_iter()
        .filter(|tag| tag.to_lowercase().contains(&search))
        .map(Some);
    all.into_iter()
        .chain(found)
        .map(|tag| TagChoice {
            chosen: tag.as_deref() == chosen,
            tag,
        })
        .collect()
}

/// The task the conversation belongs to.
pub fn task_of_conversation(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
) -> Option<ProductTask> {
    let page = store.project_page();
    let id = page
        .conversation_tasks()
        .with(|links| links.get(conversation_id).cloned())?;
    find_task(store, &id)
}

pub fn task_untracked(store: Store<WorkbenchStore>, id: &str) -> Option<ProductTask> {
    untrack(|| find_task(store, id))
}

/// The task as the page shows it. A deleted one stays while the user has unsaved text for it.
pub fn shown_task(store: Store<WorkbenchStore>, id: &str) -> Option<ProductTask> {
    find_task(store, id).or_else(|| {
        let drafts = store.project_page().drafts();
        drafts.with(|drafts| drafts.get(id).map(|draft| draft.base.clone()))
    })
}

/// Tasks others deleted while the user still has unsaved text for them.
pub fn deleted_with_edits(store: Store<WorkbenchStore>) -> Vec<ProductTask> {
    let page = store.project_page();
    page.drafts().with(|drafts| {
        page.tasks().with(|tasks| {
            drafts
                .iter()
                .filter(|(id, _)| !tasks.iter().any(|task| task.id.as_str() == *id))
                .map(|(_, draft)| draft.base.clone())
                .collect()
        })
    })
}

/// Whether the user has edits for the task that will not be saved by themselves.
pub fn waits_for_user(store: Store<WorkbenchStore>, id: &str) -> bool {
    let current = find_task(store, id);
    store.project_page().drafts().with(|drafts| {
        drafts.get(id).is_some_and(|draft| {
            draft.unsaved
                || current
                    .as_ref()
                    .is_none_or(|current| draft.conflicts_with(current))
        })
    })
}

pub fn has_unsaved_text(store: Store<WorkbenchStore>) -> bool {
    let page = store.project_page();
    untrack(|| {
        !page.drafts().with(BTreeMap::is_empty)
            || !page.milestone_drafts().with(BTreeMap::is_empty)
            || page.new_task().get().has_text()
            || page.new_milestone().get().has_text()
            || super::is_merge_edited(store)
            || page
                .assets()
                .drafts()
                .with(|drafts| drafts.values().any(AssetDraft::is_edited))
            || store
                .memories()
                .drafts()
                .with(|drafts| drafts.values().any(MemoryDraft::is_edited))
            || has_unsaved_automation(store)
    })
}

pub fn edit_draft(store: Store<WorkbenchStore>, id: &str, edit: impl FnOnce(&mut TaskDraft)) {
    let current = task_untracked(store, id);
    store.project_page().drafts().update(|drafts| {
        if !drafts.contains_key(id) {
            let Some(task) = &current else {
                return;
            };
            drafts.insert(id.to_owned(), TaskDraft::of(task));
        }
        if let Some(draft) = drafts.get_mut(id) {
            edit(draft);
            if draft.is_empty() {
                drafts.remove(id);
            }
        }
    });
}
