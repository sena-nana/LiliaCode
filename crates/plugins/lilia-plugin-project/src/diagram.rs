//! The tools to read and change the architecture diagrams of a project. The model gets none of them
//! unless it asks.

use lilia_contracts::{
    AssetContent, AssetKind, AssetUsage, Diagram, DiagramEdge, DiagramNode, ExpectedRevision,
    ProjectAsset, ProjectAssetId,
};
use lilia_product::{
    ASSET_TITLE_MAX_CHARS, DIAGRAM_MAX_CHARS, DIAGRAM_MAX_EDGES, DIAGRAM_MAX_NODES,
    DIAGRAM_NODE_ID_MAX_CHARS, DIAGRAM_NODE_NAME_MAX_CHARS, NewAsset, ProductCommand,
    ProductService,
};
use mutsuki_agent_contracts::{AgentError, AgentResult, AgentToolDescriptor};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::TaskScope;
use crate::approval::ApprovalDescription;
use crate::asset::{self, changes, in_scope, receipt};
use crate::input::{clean_line, parse, revision};
use crate::scope::product_error;
use crate::text::{block, line};
use crate::tools::{DIAGRAM_CREATE, DIAGRAM_GET, DIAGRAM_UPDATE, read, write};

const MAX_PAGE: usize = 50;

pub(crate) fn descriptors() -> Vec<AgentToolDescriptor> {
    let id = json!({ "type": "string", "minLength": 1 });
    let title = json!({ "type": "string", "minLength": 1, "maxLength": ASSET_TITLE_MAX_CHARS });
    let note = json!({ "type": "string", "maxLength": DIAGRAM_MAX_CHARS });
    let node_id = json!({
        "type": "string",
        "minLength": 1,
        "maxLength": DIAGRAM_NODE_ID_MAX_CHARS
    });
    let nodes = json!({
        "type": "array",
        "minItems": 1,
        "maxItems": DIAGRAM_MAX_NODES,
        "items": {
            "type": "object",
            "required": ["id", "name"],
            "properties": {
                "id": node_id,
                "name": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": DIAGRAM_NODE_NAME_MAX_CHARS,
                    "description": "Short, and different for every node"
                },
                "note": note,
                "path": {
                    "type": "string",
                    "description": "The file or directory it stands for, relative to the project"
                }
            },
            "additionalProperties": false
        }
    });
    let edges = json!({
        "type": "array",
        "maxItems": DIAGRAM_MAX_EDGES,
        "description": "At most one from a node to another",
        "items": {
            "type": "object",
            "required": ["from", "to"],
            "properties": {
                "from": { "type": "string", "description": "The id of a node" },
                "to": { "type": "string", "description": "The id of a node" },
                "note": note
            },
            "additionalProperties": false
        }
    });
    vec![
        read(
            DIAGRAM_GET,
            "Read one architecture diagram of this conversation's project as the user confirmed \
             it, with its revision, version and the commit it was written at. Without diagram_id, \
             list the diagrams by title. If the result has next_offset, more follow",
            json!({
                "type": "object",
                "properties": {
                    "diagram_id": id,
                    "offset": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }),
        ),
        write(
            DIAGRAM_CREATE,
            "Record an architecture diagram of this conversation's project (requires approval): \
             its parts and how they are connected, as you found them in the code. Only when the \
             user asks for it. It is laid out by itself. All texts together have at most 6000 \
             characters",
            json!({
                "type": "object",
                "required": ["title", "nodes", "edges"],
                "properties": {
                    "title": title,
                    "note": note,
                    "nodes": nodes,
                    "edges": edges
                },
                "additionalProperties": false
            }),
        ),
        write(
            DIAGRAM_UPDATE,
            "Change an architecture diagram (requires approval). Pass only the fields that \
             change. nodes and edges are the full new lists: what you leave out is removed, and a \
             node keeps its id. If the result is stale, nothing was written: look at the returned \
             diagram before you call again",
            json!({
                "type": "object",
                "required": ["diagram_id", "revision"],
                "properties": {
                    "diagram_id": id,
                    "revision": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The revision of the diagram as you last read it"
                    },
                    "title": title,
                    "note": note,
                    "nodes": nodes,
                    "edges": edges
                },
                "additionalProperties": false
            }),
        ),
    ]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetInput {
    diagram_id: Option<ProjectAssetId>,
    #[serde(default)]
    offset: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateInput {
    title: String,
    #[serde(default)]
    note: String,
    nodes: Vec<NodeInput>,
    edges: Vec<EdgeInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateInput {
    diagram_id: ProjectAssetId,
    #[serde(deserialize_with = "revision")]
    pub revision: ExpectedRevision,
    title: Option<String>,
    note: Option<String>,
    nodes: Option<Vec<NodeInput>>,
    edges: Option<Vec<EdgeInput>>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeInput {
    id: String,
    name: String,
    note: Option<String>,
    path: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EdgeInput {
    from: String,
    to: String,
    note: Option<String>,
}

pub(crate) fn parse_create(input: &Value) -> AgentResult<CreateInput> {
    let mut input: CreateInput = parse(input)?;
    clean_line("title", &mut input.title, ASSET_TITLE_MAX_CHARS)?;
    input.note = block(&input.note);
    Ok(input)
}

pub(crate) fn parse_update(input: &Value) -> AgentResult<UpdateInput> {
    let mut input: UpdateInput = parse(input)?;
    if let Some(title) = &mut input.title {
        clean_line("title", title, ASSET_TITLE_MAX_CHARS)?;
    }
    input.note = input.note.as_deref().map(block);
    if (&input.title, &input.note) == (&None, &None)
        && input.nodes.is_none()
        && input.edges.is_none()
    {
        return Err(AgentError::invalid_input(
            "pass at least one of title, note, nodes and edges",
        ));
    }
    Ok(input)
}

fn nodes(given: &[NodeInput]) -> Vec<DiagramNode> {
    let node = |node: &NodeInput| DiagramNode {
        id: node.id.trim().to_owned(),
        name: line(&node.name),
        note: node.note.as_deref().map(block).unwrap_or_default(),
        path: node.path.as_deref().map(line).unwrap_or_default(),
    };
    given.iter().map(node).collect()
}

fn edges(given: &[EdgeInput]) -> Vec<DiagramEdge> {
    let edge = |edge: &EdgeInput| DiagramEdge {
        from: edge.from.trim().to_owned(),
        to: edge.to.trim().to_owned(),
        note: edge.note.as_deref().map(block).unwrap_or_default(),
    };
    given.iter().map(edge).collect()
}

fn created(input: &CreateInput, commit: Option<String>) -> AssetContent {
    AssetContent::Diagram(Diagram {
        title: input.title.clone(),
        note: input.note.clone(),
        nodes: nodes(&input.nodes),
        edges: edges(&input.edges),
        commit,
    })
}

/// The diagram as it is now with the fields that were passed.
fn updated(asset: &ProjectAsset, input: &UpdateInput, commit: Option<String>) -> AssetContent {
    let mut diagram = diagram(asset);
    if let Some(title) = &input.title {
        diagram.title.clone_from(title);
    }
    if let Some(note) = &input.note {
        diagram.note.clone_from(note);
    }
    if let Some(given) = &input.nodes {
        diagram.nodes = nodes(given);
    }
    if let Some(given) = &input.edges {
        diagram.edges = edges(given);
    }
    diagram.commit = commit;
    AssetContent::Diagram(diagram)
}

/// With text that is safe to show, since others may have stored it.
fn diagram(asset: &ProjectAsset) -> Diagram {
    let mut diagram = asset
        .current
        .content
        .as_diagram()
        .cloned()
        .unwrap_or_default();
    diagram.title = line(&diagram.title);
    diagram.note = block(&diagram.note);
    for node in &mut diagram.nodes {
        node.name = line(&node.name);
        node.note = block(&node.note);
        node.path = line(&node.path);
    }
    for edge in &mut diagram.edges {
        edge.note = block(&edge.note);
    }
    diagram
}

pub(crate) fn create_command(
    scope: &TaskScope,
    input: &CreateInput,
    commit: Option<String>,
) -> ProductCommand {
    ProductCommand::CreateAsset(NewAsset {
        project_id: scope.project_id.clone(),
        content: created(input, commit),
        usage: AssetUsage::Disabled,
    })
}

pub(crate) fn update_command(
    service: &ProductService,
    scope: &TaskScope,
    input: &UpdateInput,
    commit: Option<String>,
) -> AgentResult<ProductCommand> {
    let asset = in_scope(service, scope, &input.diagram_id, AssetKind::Diagram)?;
    let content = updated(&asset, input, commit);
    asset::update_command(&asset, input.revision, content)
}

pub(crate) fn get(
    service: &ProductService,
    scope: &TaskScope,
    input: &GetInput,
) -> AgentResult<Value> {
    if let Some(id) = &input.diagram_id {
        return Ok(full(&in_scope(service, scope, id, AssetKind::Diagram)?));
    }
    let mut all = service
        .assets_in_project(&scope.project_id)
        .map_err(product_error)?;
    all.retain(|asset| asset.current.content.kind() == AssetKind::Diagram);
    let listed: Vec<Value> = all
        .iter()
        .skip(input.offset)
        .take(MAX_PAGE)
        .map(receipt)
        .collect();
    let end = input.offset.saturating_add(listed.len());
    let mut result = json!({ "diagrams": listed, "total": all.len() });
    if end < all.len() && end > input.offset {
        result["next_offset"] = json!(end);
    }
    Ok(result)
}

pub(crate) fn full(asset: &ProjectAsset) -> Value {
    let Diagram {
        note,
        nodes,
        edges,
        commit,
        ..
    } = diagram(asset);
    let mut shown = receipt(asset);
    shown["note"] = json!(note);
    shown["nodes"] = json!(nodes);
    shown["edges"] = json!(edges);
    shown["commit"] = json!(commit);
    shown
}

pub(crate) fn describe_create(project: &str, input: &CreateInput) -> ApprovalDescription {
    let mut description =
        ApprovalDescription::new(format!("在项目“{project}”中新建架构图：{}", input.title));
    let empty = AssetContent::Diagram(Diagram {
        title: input.title.clone(),
        ..Diagram::default()
    });
    description.changes = changes(&empty, &created(input, None));
    description
}

pub(crate) fn describe_update(
    service: &ProductService,
    scope: &TaskScope,
    input: &UpdateInput,
) -> AgentResult<ApprovalDescription> {
    asset::describe_update(
        service,
        scope,
        (&input.diagram_id, input.revision),
        AssetKind::Diagram,
        |asset| updated(asset, input, None),
    )
}
