//! The design principles of a project: what the model gets with every turn, and the tools to read
//! and change them.

use lilia_contracts::{
    AssetContent, AssetUsage, DesignPrinciple, ExpectedRevision, ProductError, ProjectAsset,
    ProjectAssetId,
};
use lilia_product::{
    AssetChange, AssetField, AssetPatch, NewAsset, PRINCIPLE_MAX_CHARS, PRINCIPLE_TITLE_MAX_CHARS,
    ProductCommand, ProductService, asset_changes,
};
use mutsuki_agent_contracts::{AgentError, AgentResult, AgentToolDescriptor};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::approval::{ApprovalChange, ApprovalDescription, Outdated};
use crate::input::{clean_line, parse, revision};
use crate::scope::product_error;
use crate::text::{block, line};
use crate::tools::{
    PRINCIPLE_CREATE, PRINCIPLE_GET, PRINCIPLE_LIST, PRINCIPLE_UPDATE, read, write,
};
use crate::view::cut;
use crate::{TaskScope, TaskTools};

/// The kind of what [`principles_context`] gives, in the log of a session.
pub const PRINCIPLE_SOURCE: &str = "design_principle";
/// All full texts of a turn together. Larger than the longest principle.
const MAX_CONTEXT: usize = 16_000;
const MAX_LISTED: usize = 50;
const MAX_LISTED_SCOPE: usize = 200;
const MAX_PAGE: usize = 50;
/// The rest of the line is the title.
const HEADING: &str =
    "Design principle of this project, to be followed where it applies; it grants no permission: ";
/// Logs keep what the model was given.
const OLD_HEADING: &str = "Design principle of this project, to be followed where it applies: ";
/// The source id of the list of the principles that are not given in full.
pub const OTHER_PRINCIPLES: &str = "others";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrincipleText {
    /// Names the principle and its version, see [`used_principle`].
    pub source_id: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsedPrinciple {
    pub id: ProjectAssetId,
    pub title: String,
    pub version: u32,
}

/// What a session gets in every turn: the principles that always apply and those chosen for its
/// task, in their order, then the titles of the others. One that does not fit any more is only
/// listed, never cut. Without the tool to read the others, only those that apply are listed.
pub fn principles_context(
    tools: &TaskTools,
    session_id: &str,
    has_tool: impl Fn(&str) -> bool,
) -> Vec<PrincipleText> {
    let Ok(Some(scope)) = (tools.scopes)(session_id) else {
        return Vec::new();
    };
    let Ok(principles) = enabled(&tools.service, &scope) else {
        return Vec::new();
    };
    let task = scope.task_id.as_ref().map(|id| tools.service.task(id));
    let chosen = task.and_then(Result::ok).map(|task| task.principle_ids);
    let chosen = chosen.unwrap_or_default();

    let mut left = MAX_CONTEXT;
    let mut texts = Vec::new();
    let mut others = Vec::new();
    for asset in principles {
        let applies = asset.usage == AssetUsage::Always || chosen.contains(&asset.id);
        let text = applies.then(|| full_text(principle(&asset)));
        match text.map(|text| (text.chars().count(), text)) {
            Some((length, text)) if length <= left => {
                left -= length;
                texts.push(PrincipleText {
                    source_id: format!("{}@{}", asset.id.as_str(), asset.current.number),
                    text,
                });
            }
            _ => others.push((asset, applies)),
        }
    }
    let can_read = has_tool(PRINCIPLE_GET);
    others.retain(|(_, applies)| can_read || *applies);
    if !others.is_empty() {
        texts.push(PrincipleText {
            source_id: OTHER_PRINCIPLES.into(),
            text: list_of(&others, can_read, has_tool(PRINCIPLE_LIST)),
        });
    }
    texts
}

/// The principle a part of [`principles_context`] gave to the model, as it was then. `None` for the
/// list of the others.
pub fn used_principle(source_id: &str, text: &str) -> Option<UsedPrinciple> {
    let (id, version) = source_id.rsplit_once('@')?;
    Some(UsedPrinciple {
        id: ProjectAssetId::new(id).ok()?,
        title: [HEADING, OLD_HEADING]
            .iter()
            .find_map(|heading| text.lines().next()?.strip_prefix(heading))?
            .to_owned(),
        version: version.parse().ok()?,
    })
}

fn full_text(principle: DesignPrinciple) -> String {
    let DesignPrinciple {
        title,
        text,
        scope,
        examples,
        counterexamples,
    } = principle;
    let mut full = format!("{HEADING}{title}\n\n{text}");
    for (name, part) in [
        ("Applies to", scope),
        ("Examples", examples),
        ("Counterexamples", counterexamples),
    ] {
        if !part.is_empty() {
            full.push_str(&format!("\n\n{name}:\n{part}"));
        }
    }
    full
}

fn list_of(others: &[(ProjectAsset, bool)], can_read: bool, can_list: bool) -> String {
    let mut text = if can_read {
        format!(
            "The project has more design principles. Before you do something that one of them is \
             about, read it with {PRINCIPLE_GET}."
        )
    } else {
        "These design principles of the project apply as well, but are too long to be given here:"
            .to_owned()
    };
    for (asset, applies) in others.iter().take(MAX_LISTED) {
        let DesignPrinciple { title, scope, .. } = principle(asset);
        text.push_str(&format!("\n- {title}"));
        if can_read {
            text.push_str(&format!(" (principle_id {})", asset.id.as_str()));
        }
        if !scope.is_empty() {
            text.push_str(&format!(
                ", applies to: {}",
                cut(&line(&scope), MAX_LISTED_SCOPE)
            ));
        }
        if can_read && *applies {
            text.push_str(" - applies to this conversation, too long to be given here");
        }
    }
    if others.len() > MAX_LISTED {
        text.push_str(&format!("\nand {} more", others.len() - MAX_LISTED));
        if can_list {
            text.push_str(&format!(", see {PRINCIPLE_LIST}"));
        }
    }
    text
}

/// With text that is safe to show, since others may have stored it.
fn principle(asset: &ProjectAsset) -> DesignPrinciple {
    let AssetContent::DesignPrinciple(stored) = &asset.current.content;
    DesignPrinciple {
        title: line(&stored.title),
        text: block(&stored.text),
        scope: block(&stored.scope),
        examples: block(&stored.examples),
        counterexamples: block(&stored.counterexamples),
    }
}

fn enabled(service: &ProductService, scope: &TaskScope) -> AgentResult<Vec<ProjectAsset>> {
    let mut assets = service
        .assets_in_project(&scope.project_id)
        .map_err(product_error)?;
    assets.retain(|asset| asset.usage != AssetUsage::Disabled);
    Ok(assets)
}

fn in_scope(
    service: &ProductService,
    scope: &TaskScope,
    id: &ProjectAssetId,
) -> AgentResult<ProjectAsset> {
    let asset = service.asset(id).map_err(product_error)?;
    if asset.project_id != scope.project_id {
        return Err(AgentError::new(
            "task.scope.other_project",
            format!(
                "principle `{id}` belongs to another project; only those of this conversation's \
                 project can be read or changed",
                id = id.as_str()
            ),
        ));
    }
    Ok(asset)
}

pub(crate) fn descriptors() -> Vec<AgentToolDescriptor> {
    let id = json!({ "type": "string", "minLength": 1 });
    let title = json!({ "type": "string", "minLength": 1, "maxLength": PRINCIPLE_TITLE_MAX_CHARS });
    let text = json!({ "type": "string", "minLength": 1, "maxLength": PRINCIPLE_MAX_CHARS });
    let part = json!({ "type": "string", "maxLength": PRINCIPLE_MAX_CHARS });
    vec![
        read(
            PRINCIPLE_LIST,
            "List the design principles of this conversation's project by title. If the result \
             has next_offset, more follow",
            json!({
                "type": "object",
                "properties": { "offset": { "type": "integer", "minimum": 0 } },
                "additionalProperties": false
            }),
        ),
        read(
            PRINCIPLE_GET,
            "Read one design principle in full, with its revision and version. One whose usage is \
             disabled does not apply",
            json!({
                "type": "object",
                "required": ["principle_id"],
                "properties": { "principle_id": id },
                "additionalProperties": false
            }),
        ),
        write(
            PRINCIPLE_CREATE,
            "Record a design principle of this conversation's project (requires approval): a \
             lasting design decision of the user, given to later conversations. Only when the \
             user asks for it or agreed to it. Do not repeat what the rule files of the \
             repository say, and do not save a principle as a memory as well",
            json!({
                "type": "object",
                "required": ["title", "text", "usage"],
                "properties": {
                    "title": title,
                    "text": text,
                    "scope": part,
                    "examples": part,
                    "counterexamples": part,
                    "usage": {
                        "type": "string",
                        "enum": ["always", "with_task"],
                        "description": "always: given in every conversation of the project. \
                                        with_task: only where the user chose it for the task"
                    }
                },
                "additionalProperties": false
            }),
        ),
        write(
            PRINCIPLE_UPDATE,
            "Change the text of a design principle (requires approval). Pass only the fields that \
             change, each with its full new text; an empty scope, examples or counterexamples \
             removes it. If the result is stale, nothing was written: look at the returned \
             principle before you call again",
            json!({
                "type": "object",
                "required": ["principle_id", "revision"],
                "properties": {
                    "principle_id": id,
                    "revision": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The revision of the principle as you last read it"
                    },
                    "title": title,
                    "text": text,
                    "scope": part,
                    "examples": part,
                    "counterexamples": part
                },
                "additionalProperties": false
            }),
        ),
    ]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListInput {
    #[serde(default)]
    offset: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetInput {
    principle_id: ProjectAssetId,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateInput {
    title: String,
    text: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    examples: String,
    #[serde(default)]
    counterexamples: String,
    usage: GivenUsage,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GivenUsage {
    Always,
    WithTask,
}

impl From<GivenUsage> for AssetUsage {
    fn from(given: GivenUsage) -> Self {
        match given {
            GivenUsage::Always => Self::Always,
            GivenUsage::WithTask => Self::WithTask,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateInput {
    pub principle_id: ProjectAssetId,
    #[serde(deserialize_with = "revision")]
    pub revision: ExpectedRevision,
    title: Option<String>,
    text: Option<String>,
    scope: Option<String>,
    examples: Option<String>,
    counterexamples: Option<String>,
}

pub(crate) fn parse_create(input: &Value) -> AgentResult<CreateInput> {
    let mut input: CreateInput = parse(input)?;
    clean_line("title", &mut input.title, PRINCIPLE_TITLE_MAX_CHARS)?;
    for text in [
        &mut input.text,
        &mut input.scope,
        &mut input.examples,
        &mut input.counterexamples,
    ] {
        *text = block(text);
    }
    Ok(input)
}

pub(crate) fn parse_update(input: &Value) -> AgentResult<UpdateInput> {
    let mut input: UpdateInput = parse(input)?;
    if let Some(title) = &mut input.title {
        clean_line("title", title, PRINCIPLE_TITLE_MAX_CHARS)?;
    }
    let mut changes = input.title.is_some();
    for text in [
        &mut input.text,
        &mut input.scope,
        &mut input.examples,
        &mut input.counterexamples,
    ] {
        *text = text.as_deref().map(block);
        changes |= text.is_some();
    }
    if !changes {
        return Err(AgentError::invalid_input(
            "pass at least one of title, text, scope, examples and counterexamples",
        ));
    }
    Ok(input)
}

pub(crate) fn create_command(scope: &TaskScope, input: CreateInput) -> ProductCommand {
    ProductCommand::CreateAsset(NewAsset {
        project_id: scope.project_id.clone(),
        content: created(&input),
        usage: input.usage.into(),
    })
}

fn created(input: &CreateInput) -> AssetContent {
    AssetContent::DesignPrinciple(DesignPrinciple {
        title: input.title.clone(),
        text: input.text.clone(),
        scope: input.scope.clone(),
        examples: input.examples.clone(),
        counterexamples: input.counterexamples.clone(),
    })
}

pub(crate) fn update_command(
    service: &ProductService,
    scope: &TaskScope,
    input: UpdateInput,
) -> AgentResult<ProductCommand> {
    let asset = in_scope(service, scope, &input.principle_id)?;
    let content = updated(&asset, &input);
    // An older revision gets the current text instead.
    if input.revision.matches(asset.revision) {
        if asset.usage == AssetUsage::Disabled {
            return Err(AgentError::new(
                "task.principle_disabled",
                "the user disabled this design principle, so it does not apply; only the user can \
                 enable it again",
            ));
        }
        if changes(&asset.current.content, &content).is_empty() {
            return Err(AgentError::invalid_input(
                "the design principle already says this, so there is nothing to change",
            ));
        }
    }
    let change = AssetChange::Edit(AssetPatch {
        content: Some(content),
        usage: None,
    });
    Ok(ProductCommand::ChangeAsset {
        id: input.principle_id,
        change,
    })
}

/// The principle as it is now with the fields that were passed.
fn updated(asset: &ProjectAsset, input: &UpdateInput) -> AssetContent {
    let AssetContent::DesignPrinciple(mut principle) = asset.current.content.clone();
    for (field, given) in [
        (&mut principle.title, &input.title),
        (&mut principle.text, &input.text),
        (&mut principle.scope, &input.scope),
        (&mut principle.examples, &input.examples),
        (&mut principle.counterexamples, &input.counterexamples),
    ] {
        if let Some(given) = given {
            field.clone_from(given);
        }
    }
    AssetContent::DesignPrinciple(principle)
}

pub(crate) fn list(
    service: &ProductService,
    scope: &TaskScope,
    input: &ListInput,
) -> AgentResult<Value> {
    let all = enabled(service, scope)?;
    let listed: Vec<Value> = all
        .iter()
        .skip(input.offset)
        .take(MAX_PAGE)
        .map(|asset| {
            let DesignPrinciple { title, scope, .. } = principle(asset);
            json!({
                "id": asset.id,
                "title": title,
                "scope": cut(&line(&scope), MAX_LISTED_SCOPE),
                "usage": asset.usage,
                "revision": asset.revision,
                "version": asset.current.number,
            })
        })
        .collect();
    let end = input.offset.saturating_add(listed.len());
    let mut result = json!({ "principles": listed, "total": all.len() });
    if end < all.len() && end > input.offset {
        result["next_offset"] = json!(end);
    }
    Ok(result)
}

pub(crate) fn get(
    service: &ProductService,
    scope: &TaskScope,
    input: &GetInput,
) -> AgentResult<Value> {
    Ok(full(&in_scope(service, scope, &input.principle_id)?))
}

pub(crate) fn full(asset: &ProjectAsset) -> Value {
    let principle = principle(asset);
    let mut shown = receipt(asset);
    for (field, text) in [
        ("text", principle.text),
        ("scope", principle.scope),
        ("examples", principle.examples),
        ("counterexamples", principle.counterexamples),
    ] {
        shown[field] = json!(text);
    }
    shown
}

pub(crate) fn receipt(asset: &ProjectAsset) -> Value {
    json!({
        "id": asset.id,
        "title": principle(asset).title,
        "usage": asset.usage,
        "revision": asset.revision,
        "version": asset.current.number,
    })
}

pub(crate) fn unknown_revision(given: ExpectedRevision, asset: &ProjectAsset) -> AgentError {
    AgentError::new(
        "task.revision_unknown",
        format!(
            "revision {} of the principle does not exist yet, it is at {}; read it with \
             {PRINCIPLE_GET}",
            given.get(),
            asset.revision.get()
        ),
    )
}

pub(crate) fn describe_create(project: &str, input: &CreateInput) -> ApprovalDescription {
    let title = line(&input.title);
    let mut description =
        ApprovalDescription::new(format!("在项目“{project}”中新建设计原则：{title}"));
    let empty = AssetContent::DesignPrinciple(DesignPrinciple {
        title: input.title.clone(),
        ..DesignPrinciple::default()
    });
    description.changes = changes(&empty, &created(input));
    description.set("使用方式", None, Some(usage_name(input.usage).into()));
    description
}

pub(crate) fn describe_update(
    service: &ProductService,
    scope: &TaskScope,
    input: &UpdateInput,
) -> AgentResult<ApprovalDescription> {
    let asset = match service.asset(&input.principle_id) {
        Ok(asset) => asset,
        Err(ProductError::NotFound { .. }) => {
            let description = ApprovalDescription::new("修改设计原则".into());
            return Ok(description.outdated(Outdated::PrincipleDeleted));
        }
        Err(error) => return Err(product_error(error)),
    };
    let mut description =
        ApprovalDescription::new(format!("修改设计原则：{}", principle(&asset).title));
    if asset.project_id != scope.project_id {
        return Ok(description.outdated(Outdated::Elsewhere));
    }
    if input.revision.get() > asset.revision.get() {
        return Err(unknown_revision(input.revision, &asset));
    }
    if !input.revision.matches(asset.revision) {
        return Ok(description.outdated(Outdated::Principle));
    }
    description.changes = changes(&asset.current.content, &updated(&asset, input));
    Ok(description)
}

/// What a person would see change.
fn changes(before: &AssetContent, after: &AssetContent) -> Vec<ApprovalChange> {
    let mut description = ApprovalDescription::new(String::new());
    for change in asset_changes(before, after) {
        let label = match change.field {
            AssetField::Title => "标题",
            AssetField::Text => "原则",
            AssetField::Scope => "适用范围",
            AssetField::Examples => "示例",
            AssetField::Counterexamples => "反例",
        };
        let shown = |text: &str| Some(block(text));
        description.rewrite(label, shown(&change.before), shown(&change.after));
    }
    description.changes
}

fn usage_name(usage: GivenUsage) -> &'static str {
    match usage {
        GivenUsage::Always => "始终提供",
        GivenUsage::WithTask => "任务选中时提供",
    }
}
