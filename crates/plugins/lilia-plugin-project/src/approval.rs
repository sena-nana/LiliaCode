//! What a person reads before deciding about a write.

use lilia_contracts::{
    AssetKind, CompletionCriterion, ExpectedRevision, MilestoneId, ProductMilestone, ProductTask,
    ProductTaskPriority, ProductTaskStatus, TaskId,
};
use lilia_product::note_basis;
use mutsuki_agent_contracts::{AgentError, AgentResult, PermissionRequest};
use serde_json::Value;

use crate::input::{CreateInput, NoteInput, ProgressInput, UpdateAction, WriteInput};
use crate::scope::{
    milestone, milestones_in_scope, open_milestone, product_error, resolve, task_in_scope,
};
use crate::text::line;
use crate::tools::{TaskTools, WRITE_TOOLS};
use crate::view::checked;
use crate::write::{Call, criterion, unknown_revision, would_apply};
use crate::{diagram, principle};

/// Longer than anything the tools accept, so only an old value is ever cut.
pub(crate) const MAX_SHOWN: usize = 8_000;
const MILESTONE: &str = "里程碑";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalDescription {
    /// The question, for example `完成任务“统一写入入口”？`.
    pub title: String,
    pub note: Option<String>,
    pub changes: Vec<ApprovalChange>,
    /// The call would not write anything any more.
    pub outdated: Option<Outdated>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outdated {
    /// The task was changed after the model read it.
    Task,
    /// The milestone it is for is gone or takes no more tasks.
    Milestone,
    /// It was changed after the model read it.
    Asset(AssetKind),
    AssetDeleted(AssetKind),
    /// The milestone or its tasks were changed after the model read them for its note.
    Note,
    /// The conversation left the project of what the call is for.
    Elsewhere,
}

impl Outdated {
    fn note(self) -> &'static str {
        match self {
            Self::Task => "任务刚刚有了新的修改，批准后也不会写入。",
            Self::Milestone => "里程碑已删除或已结束，批准后也不会写入。",
            Self::Note => "里程碑或它的任务刚刚有了新的修改，批准后也不会写入。",
            Self::Asset(AssetKind::Principle) => "这条原则刚刚有了新的修改，批准后也不会写入。",
            Self::Asset(AssetKind::Diagram) => "这张架构图刚刚有了新的修改，批准后也不会写入。",
            Self::AssetDeleted(AssetKind::Principle) => "这条原则已删除，批准后也不会写入。",
            Self::AssetDeleted(AssetKind::Diagram) => "这张架构图已删除，批准后也不会写入。",
            Self::Elsewhere => "会话已移到另一个项目，批准后也不会写入。",
        }
    }

    /// What the model gets to hear.
    pub fn refusal(self) -> &'static str {
        match self {
            Self::Task => {
                "the task was changed since you read it, so nothing was written; read it with \
                 task.get and check whether the change still makes sense"
            }
            Self::Milestone => {
                "the project has no such open milestone: it was deleted, completed or cancelled, \
                 so nothing was written; see task.milestones"
            }
            Self::Note => {
                "the milestone or its tasks were changed since you read them, so nothing was \
                 written; read the milestone with task.milestones and its tasks again, then write \
                 the note anew with the new basis"
            }
            Self::Asset(AssetKind::Principle) => {
                "the design principle was changed since you read it, so nothing was written; read \
                 it with principle.get and check whether the change still makes sense"
            }
            Self::Asset(AssetKind::Diagram) => {
                "the diagram was changed since you read it, so nothing was written; read it with \
                 diagram.get and check whether the change still makes sense"
            }
            Self::AssetDeleted(AssetKind::Principle) => {
                "the user deleted this design principle, so nothing was written and it does not \
                 apply any more"
            }
            Self::AssetDeleted(AssetKind::Diagram) => {
                "the user deleted this diagram, so nothing was written"
            }
            Self::Elsewhere => {
                "this conversation was moved to another project and what the change is for stayed \
                 in the old one, so nothing was written"
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalChange {
    Check(String),
    Uncheck(String),
    /// `None` stands for no value.
    Set {
        label: &'static str,
        before: Option<String>,
        after: Option<String>,
    },
    /// Like [`Self::Set`], for longer text that is read side by side.
    Rewrite {
        label: &'static str,
        before: Option<String>,
        after: Option<String>,
    },
    /// One of several tasks to be created, with what it gets.
    NewTask {
        title: String,
        fields: Vec<ApprovalChange>,
    },
}

impl ApprovalDescription {
    pub(crate) fn new(title: String) -> Self {
        Self {
            title,
            note: None,
            changes: Vec::new(),
            outdated: None,
        }
    }

    pub(crate) fn outdated(self, by: Outdated) -> Self {
        Self {
            note: Some(by.note().into()),
            outdated: Some(by),
            ..self
        }
    }

    pub(crate) fn set(
        &mut self,
        label: &'static str,
        before: Option<String>,
        after: Option<String>,
    ) {
        if let Some((before, after)) = differing(before, after) {
            self.changes.push(ApprovalChange::Set {
                label,
                before,
                after,
            });
        }
    }

    pub(crate) fn rewrite(
        &mut self,
        label: &'static str,
        before: Option<String>,
        after: Option<String>,
    ) {
        if let Some((before, after)) = differing(before, after) {
            self.changes.push(ApprovalChange::Rewrite {
                label,
                before,
                after,
            });
        }
    }

    /// For places that show plain text.
    pub fn to_text(&self) -> String {
        let mut lines = vec![self.title.clone()];
        lines.extend(self.note.clone());
        lines.extend(self.changes.iter().map(ApprovalChange::to_text));
        lines.join("\n")
    }
}

impl ApprovalChange {
    pub fn to_text(&self) -> String {
        match self {
            Self::Check(text) => format!("勾选条件「{text}」"),
            Self::Uncheck(text) => format!("取消勾选条件「{text}」"),
            Self::Set {
                label,
                before: None,
                after: Some(after),
            }
            | Self::Rewrite {
                label,
                before: None,
                after: Some(after),
            } => format!("{label}：{}", indented(after)),
            Self::NewTask { title, fields } => {
                let fields = fields
                    .iter()
                    .map(|field| format!("\n  {}", field.to_text().replace('\n', "\n  ")));
                format!("任务“{title}”{}", fields.collect::<String>())
            }
            Self::Set {
                label,
                before,
                after,
            }
            | Self::Rewrite {
                label,
                before,
                after,
            } => format!(
                "{label}\n  原来：{}\n  改为：{}",
                before.as_deref().map_or("无".into(), indented),
                after.as_deref().map_or("无".into(), indented),
            ),
        }
    }
}

/// Tries the call behind `request`, whose arguments are `input`, without writing. Fails with the
/// error that the call would get now. Takes the write lock of the store for a moment.
pub fn check_call(
    tools: &TaskTools,
    request: &PermissionRequest,
    input: &Value,
) -> AgentResult<()> {
    let input = WriteInput::parse(&request.tool, input)?;
    let scope = resolve(&tools.scopes, Some(&request.session_id))?;
    would_apply(&tools.service, &scope, &Call::new(request)?, input)
}

/// What is left of a call that finishes a task for a person who only agrees that its criteria are
/// met. `None` when the call does anything else.
pub fn criteria_only(tool: &str, input: &Value) -> Option<Value> {
    let WriteInput::Progress(progress) = WriteInput::parse(tool, input).ok()? else {
        return None;
    };
    let finishes = progress.status == Some(ProductTaskStatus::Done);
    if !finishes || progress.check.is_empty() || !progress.uncheck.is_empty() {
        return None;
    }
    let mut input = input.clone();
    input.as_object_mut()?.remove("status");
    Some(input)
}

/// Describes the call behind `request`, whose arguments are `input`, against the data as it is now.
/// `None` for a tool of another plugin. Only reads; whether the call can succeed is up to
/// [`check_call`].
pub fn describe_approval(
    tools: &TaskTools,
    request: &PermissionRequest,
    input: &Value,
) -> AgentResult<Option<ApprovalDescription>> {
    if !WRITE_TOOLS.contains(&request.tool.as_str()) {
        return Ok(None);
    }
    let input = WriteInput::parse(&request.tool, input)?;
    let scope = resolve(&tools.scopes, Some(&request.session_id))?;
    let siblings = || {
        tools
            .service
            .tasks_in_project(&scope.project_id)
            .map_err(product_error)
    };
    let milestones = || milestones_in_scope(&tools.service, &scope);
    let project_name = || {
        let project = tools.service.project(&scope.project_id);
        Ok::<_, AgentError>(line(&project.map_err(product_error)?.name))
    };
    let gone = |id: &MilestoneId| match tools.service.milestone(id) {
        Ok(milestone) if milestone.project_id != scope.project_id => Outdated::Elsewhere,
        _ => Outdated::Milestone,
    };
    let read_task = |id: &TaskId| task_in_scope(&tools.service, &scope, id);
    let description = match &input {
        WriteInput::Create(input) => {
            let project = project_name()?;
            let siblings = if input.depends_on.is_empty() {
                Vec::new()
            } else {
                siblings()?
            };
            let milestones = match input.milestone_id {
                Some(_) => milestones()?,
                None => Vec::new(),
            };
            let description =
                ApprovalDescription::new(format!("在项目“{project}”中新建任务“{}”？", input.title));
            let target = input.milestone_id.as_ref();
            match target.map(|id| open_milestone(&milestones, id).ok_or_else(|| gone(id))) {
                Some(Err(by)) => description.outdated(by),
                target => create(description, input, &siblings, target.and_then(Result::ok)),
            }
        }
        WriteInput::CreateMany(tasks) => {
            let project = project_name()?;
            let description =
                ApprovalDescription::new(format!("在项目“{project}”中新建 {} 个任务", tasks.len()));
            let siblings = siblings()?;
            let milestones = milestones()?;
            let target = tasks.first().and_then(|task| task.milestone_id.as_ref());
            match target.map(|id| open_milestone(&milestones, id).ok_or_else(|| gone(id))) {
                Some(Err(by)) => description.outdated(by),
                target => create_many(description, tasks, &siblings, target.and_then(Result::ok)),
            }
        }
        WriteInput::SaveNote(input) => {
            let description = ApprovalDescription::new("保存进展说明".into());
            match milestone(&milestones()?, &input.milestone_id) {
                Ok(milestone) => {
                    let notes = tools.service.milestone_notes(&scope.project_id);
                    let mut notes = notes.map_err(product_error)?.into_iter();
                    let replaces = notes.any(|note| note.milestone_id == milestone.id);
                    save_note(description, input, milestone, &siblings()?, replaces)
                }
                Err(_) => description.outdated(gone(&input.milestone_id)),
            }
        }
        WriteInput::Update(input) => {
            let task = read_task(&input.task_id)?;
            let mut description = ApprovalDescription::new(update_title(&task, &input.action));
            if is_current(input.revision, &task)? {
                if let UpdateAction::SetMilestone { milestone_id } = &input.action {
                    description =
                        set_milestone(description, &task, milestone_id.as_ref(), &milestones()?);
                } else {
                    update(&mut description, &task, &input.action, &siblings()?)?;
                }
            } else {
                description = description.outdated(Outdated::Task);
            }
            description
        }
        WriteInput::Progress(input) => {
            let task = read_task(&input.task_id)?;
            let mut description = ApprovalDescription::new(progress_title(&task, input));
            if is_current(input.revision, &task)? {
                progress(&mut description, &task, input)?;
            } else {
                description = description.outdated(Outdated::Task);
            }
            description
        }
        WriteInput::CreatePrinciple(input) => principle::describe_create(&project_name()?, input),
        WriteInput::UpdatePrinciple(input) => {
            principle::describe_update(&tools.service, &scope, input)?
        }
        WriteInput::CreateDiagram(input) => diagram::describe_create(&project_name()?, input),
        WriteInput::UpdateDiagram(input) => {
            diagram::describe_update(&tools.service, &scope, input)?
        }
    };
    Ok(Some(description))
}

/// Whether the model has read `task` as it is. An older revision never comes back, but one that does
/// not exist yet may be the current one when the call runs, so nothing can be said about it.
fn is_current(given: ExpectedRevision, task: &ProductTask) -> AgentResult<bool> {
    if given.get() > task.revision.get() {
        return Err(unknown_revision(given, task));
    }
    Ok(given.matches(task.revision))
}

fn create(
    mut description: ApprovalDescription,
    input: &CreateInput,
    siblings: &[ProductTask],
    milestone: Option<&ProductMilestone>,
) -> ApprovalDescription {
    description.set(MILESTONE, None, milestone.map(milestone_name));
    description.set("说明", None, input.description.clone());
    if let Some(priority) = input.priority {
        description.set("优先级", None, Some(priority_name(priority).into()));
    }
    description.set("标签", None, tag_names(&input.tags));
    for text in &input.completion_criteria {
        description.set("完成条件", None, Some(text.clone()));
    }
    description.set("依赖任务", None, task_names(&input.depends_on, siblings));
    if input.link_conversation {
        description.set("关联会话", None, Some("当前会话".into()));
    }
    description
}

fn create_many(
    mut description: ApprovalDescription,
    tasks: &[CreateInput],
    siblings: &[ProductTask],
    milestone: Option<&ProductMilestone>,
) -> ApprovalDescription {
    description.set(MILESTONE, None, milestone.map(milestone_name));
    for task in tasks {
        let fields = create(
            ApprovalDescription::new(String::new()),
            task,
            siblings,
            None,
        );
        description.changes.push(ApprovalChange::NewTask {
            title: task.title.clone(),
            fields: fields.changes,
        });
    }
    description
}

fn save_note(
    mut description: ApprovalDescription,
    input: &NoteInput,
    milestone: &ProductMilestone,
    tasks: &[ProductTask],
    replaces: bool,
) -> ApprovalDescription {
    description.set(MILESTONE, None, Some(milestone_name(milestone)));
    if note_basis(milestone, tasks) != input.basis {
        return description.outdated(Outdated::Note);
    }
    description.set("说明", None, Some(input.text.clone()));
    let mut inside = tasks.to_vec();
    inside.retain(|task| task.milestone_id.as_ref() == Some(&milestone.id));
    let ids: Vec<TaskId> = inside.iter().map(|task| task.id.clone()).collect();
    description.set("依据", None, task_names(&ids, &inside));
    if replaces {
        description.note = Some("会替换现有的进展说明。".into());
    }
    description
}

fn update_title(task: &ProductTask, action: &UpdateAction) -> String {
    let title = shortened(&task.title);
    match action {
        UpdateAction::Edit { .. } => format!("修改任务“{title}”？"),
        UpdateAction::SetDependencies { .. } => format!("修改任务“{title}”的依赖？"),
        UpdateAction::SetMilestone { .. } => format!("修改任务“{title}”的里程碑？"),
        UpdateAction::AddCriterion { .. } => format!("为任务“{title}”添加完成条件？"),
        UpdateAction::EditCriterion { .. } => format!("修改任务“{title}”的完成条件？"),
        UpdateAction::RemoveCriterion { .. } => format!("移除任务“{title}”的完成条件？"),
        UpdateAction::LinkConversation {} => format!("将当前会话关联到任务“{title}”？"),
    }
}

fn update(
    description: &mut ApprovalDescription,
    task: &ProductTask,
    action: &UpdateAction,
    siblings: &[ProductTask],
) -> AgentResult<()> {
    match action {
        UpdateAction::Edit {
            title,
            description: text,
            priority,
            tags,
        } => {
            if let Some(title) = title {
                description.set("标题", Some(task.title.clone()), Some(title.clone()));
            }
            if let Some(text) = text {
                description.set("说明", task.description.clone(), Some(text.clone()));
            }
            if let Some(priority) = priority {
                description.set(
                    "优先级",
                    Some(priority_name(task.priority).into()),
                    Some(priority_name(*priority).into()),
                );
            }
            if let Some(tags) = tags {
                description.set("标签", tag_names(&task.tags), tag_names(tags));
            }
        }
        UpdateAction::SetDependencies { depends_on } => description.set(
            "依赖任务",
            task_names(&task.depends_on, siblings),
            task_names(depends_on, siblings),
        ),
        UpdateAction::AddCriterion { text } => {
            description.set("完成条件", None, Some(text.clone()));
        }
        UpdateAction::EditCriterion { criterion_id, text } => {
            let old = criterion(task, criterion_id)?;
            description.set("完成条件", Some(old.text.clone()), Some(text.clone()));
            if is_checked(old) && !description.changes.is_empty() {
                description.note = Some("修改后需要重新勾选。".into());
            }
        }
        UpdateAction::RemoveCriterion { criterion_id } => {
            let old = criterion(task, criterion_id)?;
            description.set("完成条件", Some(old.text.clone()), None);
        }
        UpdateAction::SetMilestone { .. } | UpdateAction::LinkConversation {} => {}
    }
    Ok(())
}

fn set_milestone(
    mut description: ApprovalDescription,
    task: &ProductTask,
    target: Option<&MilestoneId>,
    milestones: &[ProductMilestone],
) -> ApprovalDescription {
    if task.milestone_id.as_ref() == target {
        return description;
    }
    let after = target.map(|id| open_milestone(milestones, id));
    if after == Some(None) {
        return description.outdated(Outdated::Milestone);
    }
    let before = task.milestone_id.as_ref().map(|id| {
        let known = milestones.iter().find(|milestone| &milestone.id == id);
        known.map_or_else(|| "无法读取的里程碑".into(), milestone_name)
    });
    // Two milestones can have the same name.
    description.changes.push(ApprovalChange::Set {
        label: MILESTONE,
        before,
        after: after.flatten().map(milestone_name),
    });
    description
}

fn progress_title(task: &ProductTask, input: &ProgressInput) -> String {
    let title = shortened(&task.title);
    match input.status {
        Some(ProductTaskStatus::Done) => format!("完成任务“{title}”？"),
        Some(ProductTaskStatus::Cancelled) => format!("取消任务“{title}”？"),
        Some(status) => format!("将任务“{title}”标为{}？", status_name(status)),
        None if input.uncheck.is_empty() => format!("勾选任务“{title}”的完成条件？"),
        None if input.check.is_empty() => format!("取消勾选任务“{title}”的完成条件？"),
        None => format!("更新任务“{title}”的完成条件？"),
    }
}

fn progress(
    description: &mut ApprovalDescription,
    task: &ProductTask,
    input: &ProgressInput,
) -> AgentResult<()> {
    let mut open = task.completion_criteria.len() - checked(task);
    for id in &input.check {
        let criterion = criterion(task, id)?;
        if !is_checked(criterion) {
            open -= 1;
            let text = shortened(&criterion.text);
            description.changes.push(ApprovalChange::Check(text));
        }
    }
    for id in &input.uncheck {
        let criterion = criterion(task, id)?;
        if is_checked(criterion) {
            open += 1;
            let text = shortened(&criterion.text);
            description.changes.push(ApprovalChange::Uncheck(text));
        }
    }
    if let Some(status) = input.status {
        // The title already says that the task gets finished.
        if status != ProductTaskStatus::Done {
            description.set(
                "状态",
                Some(status_name(task.status).into()),
                Some(status_name(status).into()),
            );
        }
        description.set(
            "受阻原因",
            task.blocked_reason.clone(),
            input.blocked_reason.clone(),
        );
        if status == ProductTaskStatus::Done {
            description.note = if open > 0 {
                Some(format!("还有 {open} 个完成条件没有勾选。"))
            } else if input.check.is_empty() {
                None
            } else {
                Some("代理认为剩余条件已满足。".into())
            };
        }
    }
    Ok(())
}

fn is_checked(criterion: &CompletionCriterion) -> bool {
    criterion.checked_at.is_some()
}

fn status_name(status: ProductTaskStatus) -> &'static str {
    match status {
        ProductTaskStatus::Todo => "待开始",
        ProductTaskStatus::InProgress => "进行中",
        ProductTaskStatus::Blocked => "受阻",
        ProductTaskStatus::Done => "已完成",
        ProductTaskStatus::Cancelled => "已取消",
    }
}

fn priority_name(priority: ProductTaskPriority) -> &'static str {
    match priority {
        ProductTaskPriority::Low => "低",
        ProductTaskPriority::Normal => "普通",
        ProductTaskPriority::High => "高",
        ProductTaskPriority::Urgent => "紧急",
    }
}

fn tag_names(tags: &[String]) -> Option<String> {
    (!tags.is_empty()).then(|| tags.join("、"))
}

fn task_names(ids: &[TaskId], siblings: &[ProductTask]) -> Option<String> {
    let names: Vec<String> = ids
        .iter()
        .map(|id| {
            siblings.iter().find(|task| &task.id == id).map_or_else(
                || line(id.as_str()),
                |task| format!("“{}”", line(&task.title)),
            )
        })
        .collect();
    (!names.is_empty()).then(|| names.join("、"))
}

fn milestone_name(milestone: &ProductMilestone) -> String {
    format!("“{}”", shortened(&milestone.title))
}

fn differing(
    before: Option<String>,
    after: Option<String>,
) -> Option<(Option<String>, Option<String>)> {
    let shown = |text: Option<String>| {
        text.filter(|text| !text.is_empty())
            .map(|text| shortened(&text))
    };
    let (before, after) = (shown(before), shown(after));
    (before != after).then_some((before, after))
}

fn shortened(text: &str) -> String {
    let length = text.chars().count();
    if length <= MAX_SHOWN {
        return text.to_owned();
    }
    let start: String = text.chars().take(MAX_SHOWN).collect();
    format!("{start}…（共 {length} 字，未全部显示）")
}

fn indented(text: &str) -> String {
    text.replace('\n', "\n    ")
}
