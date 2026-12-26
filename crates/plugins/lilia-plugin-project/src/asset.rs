//! What the tools for design principles and for diagrams have in common.

use lilia_contracts::{
    AssetContent, AssetKind, ExpectedRevision, ProductError, ProjectAsset, ProjectAssetId,
};
use lilia_product::{AssetChange, AssetField, AssetPatch, ProductCommand, ProductService};
use mutsuki_agent_contracts::{AgentError, AgentResult};
use serde_json::{Value, json};

use crate::approval::{ApprovalChange, ApprovalDescription, MAX_SHOWN, Outdated};
use crate::scope::product_error;
use crate::text::{block, line};
use crate::tools::{DIAGRAM_GET, PRINCIPLE_GET};
use crate::{TaskScope, diagram, principle};

/// The field of a result that holds one.
pub(crate) fn field(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Principle => "principle",
        AssetKind::Diagram => "diagram",
    }
}

pub(crate) fn full(asset: &ProjectAsset) -> Value {
    match asset.current.content.kind() {
        AssetKind::Principle => principle::full(asset),
        AssetKind::Diagram => diagram::full(asset),
    }
}

pub(crate) fn receipt(asset: &ProjectAsset) -> Value {
    let mut shown = json!({
        "id": asset.id,
        "title": line(asset.title()),
        "revision": asset.revision,
        "version": asset.current.number,
    });
    if asset.current.content.kind() == AssetKind::Principle {
        shown["usage"] = json!(asset.usage);
    }
    shown
}

pub(crate) fn in_scope(
    service: &ProductService,
    scope: &TaskScope,
    id: &ProjectAssetId,
    kind: AssetKind,
) -> AgentResult<ProjectAsset> {
    let asset = service.asset(id).map_err(product_error)?;
    let name = field(kind);
    if asset.current.content.kind() != kind {
        return Err(AgentError::not_found(format!(
            "there is no {name} `{}`",
            id.as_str()
        )));
    }
    if asset.project_id != scope.project_id {
        return Err(AgentError::new(
            "task.scope.other_project",
            format!(
                "{name} `{id}` belongs to another project; only those of this conversation's \
                 project can be read or changed",
                id = id.as_str()
            ),
        ));
    }
    Ok(asset)
}

/// Refuses a call that would change nothing a person can see. Whoever read an older revision gets
/// the current state instead.
pub(crate) fn update_command(
    asset: &ProjectAsset,
    revision: ExpectedRevision,
    content: AssetContent,
) -> AgentResult<ProductCommand> {
    if revision.matches(asset.revision) && changes(&asset.current.content, &content).is_empty() {
        return Err(AgentError::invalid_input(format!(
            "the {} already says this, so there is nothing to change",
            field(asset.current.content.kind())
        )));
    }
    Ok(ProductCommand::ChangeAsset {
        id: asset.id.clone(),
        change: AssetChange::Edit(AssetPatch {
            content: Some(content),
            usage: None,
        }),
    })
}

pub(crate) fn unknown_revision(given: ExpectedRevision, asset: &ProjectAsset) -> AgentError {
    let kind = asset.current.content.kind();
    let get_tool = match kind {
        AssetKind::Principle => PRINCIPLE_GET,
        AssetKind::Diagram => DIAGRAM_GET,
    };
    AgentError::new(
        "task.revision_unknown",
        format!(
            "revision {} of the {} does not exist yet, it is at {}; read it with {}",
            given.get(),
            field(kind),
            asset.revision.get(),
            get_tool,
        ),
    )
}

pub(crate) fn describe_update(
    service: &ProductService,
    scope: &TaskScope,
    (id, revision): (&ProjectAssetId, ExpectedRevision),
    kind: AssetKind,
    updated: impl FnOnce(&ProjectAsset) -> AssetContent,
) -> AgentResult<ApprovalDescription> {
    let title = match kind {
        AssetKind::Principle => "修改设计原则",
        AssetKind::Diagram => "修改架构图",
    };
    let asset = match service.asset(id) {
        Ok(asset) => asset,
        Err(ProductError::NotFound { .. }) => {
            let description = ApprovalDescription::new(title.into());
            return Ok(description.outdated(Outdated::AssetDeleted(kind)));
        }
        Err(error) => return Err(product_error(error)),
    };
    let mut description = ApprovalDescription::new(format!("{title}：{}", line(asset.title())));
    if asset.project_id != scope.project_id {
        return Ok(description.outdated(Outdated::Elsewhere));
    }
    in_scope(service, scope, id, kind)?;
    if revision.get() > asset.revision.get() {
        return Err(unknown_revision(revision, &asset));
    }
    if !revision.matches(asset.revision) {
        return Ok(description.outdated(Outdated::Asset(kind)));
    }
    description.changes = changes(&asset.current.content, &updated(&asset));
    Ok(description)
}

/// What a person would see change. Nodes and edges that come or go are listed together, after those
/// that stay.
pub(crate) fn changes(before: &AssetContent, after: &AssetContent) -> Vec<ApprovalChange> {
    let mut description = ApprovalDescription::new(String::new());
    let mut lists: Vec<(&'static str, bool, Vec<String>)> = Vec::new();
    let mut listed_field = None;
    for change in lilia_product::asset_changes(before, after) {
        let shown = |text: &str| match change.field {
            AssetField::Node | AssetField::Edge => indented(&block(text)),
            _ => block(text),
        };
        let (before, after) = (shown(&change.before), shown(&change.after));
        if listed_field != Some(change.field) {
            add_lists(&mut description, &mut lists);
            listed_field = Some(change.field);
        }
        let (added, removed) = match change.field {
            AssetField::Node => ("增加节点", "删除节点"),
            AssetField::Edge => ("增加连线", "删除连线"),
            _ => ("", ""),
        };
        let listed = match (added.is_empty(), before.is_empty(), after.is_empty()) {
            (false, true, _) => Some((added, true, after.clone())),
            (false, _, true) => Some((removed, false, before.clone())),
            _ => None,
        };
        let Some((label, is_new, text)) = listed else {
            description.rewrite(field_label(change.field), Some(before), Some(after));
            continue;
        };
        match lists.iter_mut().find(|list| list.0 == label) {
            Some((.., texts)) => texts.push(text),
            None => lists.push((label, is_new, vec![text])),
        }
    }
    add_lists(&mut description, &mut lists);
    description.changes
}

/// Sets off what is said about a node or an edge, so that no line of it looks like another one.
fn indented(text: &str) -> String {
    let mut lines = text.lines();
    let mut shown = lines.next().unwrap_or_default().to_owned();
    for line in lines {
        shown.push('\n');
        if !line.trim().is_empty() {
            shown.push_str("　　");
            shown.push_str(line);
        }
    }
    shown
}

/// In as many parts as it takes to show all of it.
fn add_lists(
    description: &mut ApprovalDescription,
    lists: &mut Vec<(&'static str, bool, Vec<String>)>,
) {
    for (label, is_new, texts) in lists.drain(..) {
        let gap = if texts.iter().any(|text| text.contains('\n')) {
            "\n\n"
        } else {
            "\n"
        };
        let mut parts = vec![String::new()];
        for text in texts {
            let part = parts.last_mut().expect("there is a first part");
            if part.is_empty() {
                *part = text;
            } else if part.chars().count() + text.chars().count() + gap.len() > MAX_SHOWN {
                parts.push(text);
            } else {
                part.push_str(gap);
                part.push_str(&text);
            }
        }
        for part in parts {
            let (before, after) = if is_new {
                (None, Some(part))
            } else {
                (Some(part), None)
            };
            description.rewrite(label, before, after);
        }
    }
}

fn field_label(field: AssetField) -> &'static str {
    match field {
        AssetField::Title => "标题",
        AssetField::Text => "原则",
        AssetField::Scope => "适用范围",
        AssetField::Examples => "示例",
        AssetField::Counterexamples => "反例",
        AssetField::Node => "修改节点",
        AssetField::Edge => "修改连线",
        AssetField::Note => "说明",
    }
}
