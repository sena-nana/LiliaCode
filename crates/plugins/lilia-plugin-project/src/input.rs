//! What the model may pass, and nothing else.

use lilia_contracts::{
    ExpectedRevision, MilestoneId, ProductTaskPriority, ProductTaskStatus, TaskId,
};
use mutsuki_agent_contracts::{AgentError, AgentResult};
use serde::de::{DeserializeOwned, Error};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::text::{block, line};
use crate::tools::{
    CREATE, CREATE_MANY, DIAGRAM_CREATE, DIAGRAM_UPDATE, PRINCIPLE_CREATE, PRINCIPLE_UPDATE,
    SAVE_MILESTONE_NOTE, SET_PROGRESS, UPDATE, unknown,
};
use crate::{diagram, principle};

pub(crate) const MAX_TITLE: usize = 200;
/// Also what `task.get` returns at once, so that a description can be read whole before it is
/// replaced.
pub(crate) const MAX_DESCRIPTION: usize = 8_000;
pub(crate) const MAX_CRITERION: usize = 500;
pub(crate) const MAX_REASON: usize = 500;
pub(crate) const MAX_TAG: usize = 50;
pub(crate) const MAX_TAGS: usize = 20;
pub(crate) const MAX_IDS: usize = 50;

/// They come from the host. Naming them in the refusal tells the model that this is no misspelling.
const FROM_HOST: &[&str] = &[
    "actor",
    "agent",
    "user",
    "project",
    "projectid",
    "conversation",
    "conversationid",
    "session",
    "sessionid",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListInput {
    pub status: Option<ProductTaskStatus>,
    pub milestone_id: Option<MilestoneId>,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub offset: usize,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetInput {
    pub task_id: Option<TaskId>,
    #[serde(default)]
    pub description_offset: usize,
    #[serde(default)]
    pub criteria_offset: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MilestonesInput {
    pub milestone_id: Option<MilestoneId>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub description_offset: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateInput {
    pub title: String,
    pub description: Option<String>,
    pub priority: Option<ProductTaskPriority>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub completion_criteria: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<TaskId>,
    pub milestone_id: Option<MilestoneId>,
    #[serde(default)]
    pub link_conversation: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NoteInput {
    pub milestone_id: MilestoneId,
    pub basis: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub(crate) struct UpdateInput {
    pub task_id: TaskId,
    pub revision: ExpectedRevision,
    pub action: UpdateAction,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum UpdateAction {
    Edit {
        title: Option<String>,
        /// An empty one removes it.
        description: Option<String>,
        priority: Option<ProductTaskPriority>,
        tags: Option<Vec<String>>,
    },
    SetDependencies {
        depends_on: Vec<TaskId>,
    },
    SetMilestone {
        /// Empty for none. Left out it is an error, so that a model cannot unlink by forgetting it.
        #[serde(deserialize_with = "milestone")]
        milestone_id: Option<MilestoneId>,
    },
    AddCriterion {
        text: String,
    },
    EditCriterion {
        criterion_id: String,
        text: String,
    },
    RemoveCriterion {
        criterion_id: String,
    },
    LinkConversation {},
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProgressInput {
    pub task_id: TaskId,
    #[serde(deserialize_with = "revision")]
    pub revision: ExpectedRevision,
    #[serde(default)]
    pub check: Vec<String>,
    #[serde(default)]
    pub uncheck: Vec<String>,
    pub status: Option<ProductTaskStatus>,
    pub blocked_reason: Option<String>,
}

#[derive(Clone)]
pub(crate) enum WriteInput {
    Create(CreateInput),
    /// All for the same milestone, or none of them for one.
    CreateMany(Vec<CreateInput>),
    Update(UpdateInput),
    Progress(ProgressInput),
    SaveNote(NoteInput),
    CreatePrinciple(principle::CreateInput),
    UpdatePrinciple(principle::UpdateInput),
    CreateDiagram(diagram::CreateInput),
    UpdateDiagram(diagram::UpdateInput),
}

impl WriteInput {
    pub fn parse(tool: &str, input: &Value) -> AgentResult<Self> {
        match tool {
            CREATE => create(input).map(Self::Create),
            CREATE_MANY => create_many(input).map(Self::CreateMany),
            UPDATE => update(input).map(Self::Update),
            SET_PROGRESS => progress(input).map(Self::Progress),
            SAVE_MILESTONE_NOTE => note(input).map(Self::SaveNote),
            PRINCIPLE_CREATE => principle::parse_create(input).map(Self::CreatePrinciple),
            PRINCIPLE_UPDATE => principle::parse_update(input).map(Self::UpdatePrinciple),
            DIAGRAM_CREATE => diagram::parse_create(input).map(Self::CreateDiagram),
            DIAGRAM_UPDATE => diagram::parse_update(input).map(Self::UpdateDiagram),
            _ => Err(unknown(tool)),
        }
    }
}

pub(crate) fn parse<T: DeserializeOwned>(input: &Value) -> AgentResult<T> {
    read(given(input)?)
}

/// The fields that were passed. Models also send `null` for those they leave out.
fn given(input: &Value) -> AgentResult<Map<String, Value>> {
    let mut fields = input
        .as_object()
        .ok_or_else(|| AgentError::invalid_input("tool input must be a JSON object"))?
        .clone();
    fields.retain(|_, value| !value.is_null());
    for field in fields.keys() {
        let plain = field.replace(['_', '-'], "").to_ascii_lowercase();
        if FROM_HOST.contains(&plain.as_str()) {
            return Err(AgentError::new(
                "task.scope.from_host",
                format!(
                    "`{field}` cannot be passed: the actor, project and conversation are those of \
                     the current session"
                ),
            ));
        }
    }
    Ok(fields)
}

fn read<T: DeserializeOwned>(fields: Map<String, Value>) -> AgentResult<T> {
    serde_json::from_value(Value::Object(fields))
        .map_err(|error| AgentError::invalid_input(error.to_string()))
}

fn milestone<'de, D: Deserializer<'de>>(from: D) -> Result<Option<MilestoneId>, D::Error> {
    let id = String::deserialize(from)?;
    Ok(MilestoneId::new(id.trim()).ok())
}

/// Some models put numbers in quotes.
pub(crate) fn revision<'de, D: Deserializer<'de>>(from: D) -> Result<ExpectedRevision, D::Error> {
    let number = match Value::deserialize(from)? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    };
    number
        .and_then(|number| ExpectedRevision::new(number).ok())
        .ok_or_else(|| {
            D::Error::custom("revision must be a whole number above 0 without a decimal point")
        })
}

fn create(input: &Value) -> AgentResult<CreateInput> {
    clean_new_task(parse(input)?)
}

fn create_many(input: &Value) -> AgentResult<Vec<CreateInput>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Several {
        milestone_id: Option<MilestoneId>,
        tasks: Vec<Value>,
    }
    let Several {
        milestone_id,
        tasks,
    } = parse(input)?;
    let one = |task: &Value| {
        let mut task: CreateInput = parse(task)?;
        if task.milestone_id.is_some() || task.link_conversation {
            return Err(AgentError::invalid_input(
                "a task among several takes neither `milestone_id`, which goes beside `tasks`, \
                 nor `link_conversation`",
            ));
        }
        task.milestone_id.clone_from(&milestone_id);
        clean_new_task(task)
    };
    tasks
        .iter()
        .enumerate()
        .map(|(index, task)| {
            one(task).map_err(|error| AgentError {
                message: format!("task {}: {}", index + 1, error.message),
                ..error
            })
        })
        .collect()
}

fn note(input: &Value) -> AgentResult<NoteInput> {
    let mut input: NoteInput = parse(input)?;
    input.text = block(&input.text);
    Ok(input)
}

fn clean_new_task(mut input: CreateInput) -> AgentResult<CreateInput> {
    clean_line("title", &mut input.title, MAX_TITLE)?;
    if let Some(description) = &mut input.description {
        clean_description(description)?;
    }
    clean_tags(&mut input.tags)?;
    count_fits(
        "completion_criteria",
        input.completion_criteria.len(),
        MAX_IDS,
    )?;
    for text in &mut input.completion_criteria {
        clean_line("completion_criteria", text, MAX_CRITERION)?;
    }
    count_fits("depends_on", input.depends_on.len(), MAX_IDS)?;
    Ok(input)
}

fn update(input: &Value) -> AgentResult<UpdateInput> {
    #[derive(Deserialize)]
    struct Target {
        task_id: TaskId,
        #[serde(deserialize_with = "revision")]
        revision: ExpectedRevision,
    }
    let mut fields = given(input)?;
    let Target { task_id, revision } = read(fields.clone())?;
    fields.remove("task_id");
    fields.remove("revision");
    let mut action: UpdateAction = read(fields)?;
    match &mut action {
        UpdateAction::Edit {
            title: None,
            description: None,
            priority: None,
            tags: None,
        } => {
            return Err(AgentError::invalid_input(
                "`edit` needs at least one of title, description, priority and tags",
            ));
        }
        UpdateAction::Edit {
            title,
            description,
            tags,
            ..
        } => {
            if let Some(title) = title {
                clean_line("title", title, MAX_TITLE)?;
            }
            if let Some(description) = description {
                clean_description(description)?;
            }
            if let Some(tags) = tags {
                clean_tags(tags)?;
            }
        }
        UpdateAction::SetDependencies { depends_on } => {
            count_fits("depends_on", depends_on.len(), MAX_IDS)?;
        }
        UpdateAction::AddCriterion { text } | UpdateAction::EditCriterion { text, .. } => {
            clean_line("text", text, MAX_CRITERION)?;
        }
        UpdateAction::SetMilestone { .. }
        | UpdateAction::RemoveCriterion { .. }
        | UpdateAction::LinkConversation {} => {}
    }
    Ok(UpdateInput {
        task_id,
        revision,
        action,
    })
}

fn progress(input: &Value) -> AgentResult<ProgressInput> {
    let mut input: ProgressInput = parse(input)?;
    count_fits("check", input.check.len(), MAX_IDS)?;
    count_fits("uncheck", input.uncheck.len(), MAX_IDS)?;
    without_repetitions(&mut input.check);
    without_repetitions(&mut input.uncheck);
    input.blocked_reason = input
        .blocked_reason
        .map(|reason| line(&reason))
        .filter(|reason| !reason.is_empty());
    fits(
        "blocked_reason",
        input.blocked_reason.as_deref().unwrap_or_default(),
        MAX_REASON,
    )?;
    if input.check.is_empty() && input.uncheck.is_empty() && input.status.is_none() {
        return Err(AgentError::invalid_input(
            "pass at least one of check, uncheck and status",
        ));
    }
    if let Some(id) = input.check.iter().find(|id| input.uncheck.contains(id)) {
        return Err(AgentError::invalid_input(format!(
            "criterion `{id}` is in both check and uncheck"
        )));
    }
    if input.blocked_reason.is_some() && input.status != Some(ProductTaskStatus::Blocked) {
        return Err(AgentError::invalid_input(
            "`blocked_reason` goes with status blocked only",
        ));
    }
    Ok(input)
}

fn without_repetitions(ids: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
}

pub(crate) fn clean_line(field: &str, text: &mut String, max: usize) -> AgentResult<()> {
    *text = line(text);
    if text.is_empty() {
        return Err(AgentError::invalid_input(format!(
            "`{field}` must not be empty"
        )));
    }
    fits(field, text, max)
}

/// An empty one is allowed and removes the description.
fn clean_description(text: &mut String) -> AgentResult<()> {
    *text = block(text);
    fits("description", text, MAX_DESCRIPTION)
}

fn clean_tags(tags: &mut Vec<String>) -> AgentResult<()> {
    count_fits("tags", tags.len(), MAX_TAGS)?;
    for tag in tags.iter_mut() {
        *tag = line(tag);
        fits("tags", tag, MAX_TAG)?;
    }
    tags.retain(|tag| !tag.is_empty());
    Ok(())
}

fn fits(field: &str, text: &str, max: usize) -> AgentResult<()> {
    if text.chars().count() > max {
        return Err(AgentError::invalid_input(format!(
            "`{field}` is longer than {max} characters"
        )));
    }
    Ok(())
}

fn count_fits(field: &str, count: usize, max: usize) -> AgentResult<()> {
    if count > max {
        return Err(AgentError::invalid_input(format!(
            "`{field}` has more than {max} entries"
        )));
    }
    Ok(())
}
