//! Commands on the assets of a project. What an asset says is only ever changed by a new version, so
//! the newest version is always the one in force.

use lilia_contracts::{
    AssetContent, AssetUsage, AssetVersion, DesignPrinciple, ExpectedRevision, ProductEntity,
    ProductEntityKind, ProductRevision, ProjectArchiveState, ProjectAsset, ProjectAssetId,
    ProjectId,
};
use lilia_storage::ProductTx;
use serde::Serialize;

use crate::service::{Applied, AppliedEvent, Context};
use crate::task::{invalid, not_found, refused};
use crate::{AssetChange, AssetPatch, CommandError, CommandValue, NewAsset, diagram, visible_line};

/// Of every kind of asset.
pub const ASSET_TITLE_MAX_CHARS: usize = 200;
/// Of all fields but the title together.
pub const PRINCIPLE_MAX_CHARS: usize = 6_000;
pub(crate) const PRINCIPLES_CHANGED: &str = "principles_changed";

/// Versions of an asset, the newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetVersions {
    pub items: Vec<AssetVersion>,
    /// There are more below the last one.
    pub has_older: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetField {
    Title,
    Text,
    Scope,
    Examples,
    Counterexamples,
    /// One node or edge of a diagram. Without text before it is new, without text after it is gone.
    Node,
    Edge,
    /// What is said about a diagram as a whole.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetFieldChange {
    pub field: AssetField,
    pub before: String,
    pub after: String,
}

/// How two contents of the same kind differ, in the order in which they are read.
pub fn asset_changes(before: &AssetContent, after: &AssetContent) -> Vec<AssetFieldChange> {
    match (before, after) {
        (AssetContent::DesignPrinciple(before), AssetContent::DesignPrinciple(after)) => {
            principle_changes(before, after)
        }
        (AssetContent::Diagram(before), AssetContent::Diagram(after)) => {
            diagram::changes(before, after)
        }
        _ => Vec::new(),
    }
}

fn principle_changes(before: &DesignPrinciple, after: &DesignPrinciple) -> Vec<AssetFieldChange> {
    [
        (AssetField::Title, &before.title, &after.title),
        (AssetField::Text, &before.text, &after.text),
        (AssetField::Scope, &before.scope, &after.scope),
        (AssetField::Examples, &before.examples, &after.examples),
        (
            AssetField::Counterexamples,
            &before.counterexamples,
            &after.counterexamples,
        ),
    ]
    .into_iter()
    .filter(|(_, before, after)| before != after)
    .map(|(field, before, after)| AssetFieldChange {
        field,
        before: before.clone(),
        after: after.clone(),
    })
    .collect()
}

/// What counts towards [`PRINCIPLE_MAX_CHARS`].
pub fn principle_chars(principle: &DesignPrinciple) -> usize {
    let DesignPrinciple {
        title: _,
        text,
        scope,
        examples,
        counterexamples,
    } = principle;
    [text, scope, examples, counterexamples]
        .into_iter()
        .map(|field| field.trim().chars().count())
        .sum()
}

pub(crate) fn create(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    new: &NewAsset,
) -> Result<Applied, CommandError> {
    let project = tx
        .project(&new.project_id)?
        .ok_or_else(|| not_found("project", new.project_id.as_str()))?;
    if project.archive == ProjectArchiveState::Archived {
        return Err(refused("an archived project takes no new assets"));
    }
    check_usage(&new.content, new.usage)?;
    let asset = ProjectAsset {
        id: ProjectAssetId::new(format!("asset-{}", uuid::Uuid::new_v4()))?,
        project_id: new.project_id.clone(),
        usage: new.usage,
        sort_order: tx.next_asset_order(&new.project_id)?,
        current: version(context, 1, checked(&new.content)?, None),
        revision: ProductRevision::INITIAL,
    };
    tx.insert_asset(&asset)?;
    let events = vec![event(&asset, "created")];
    Ok(applied(asset, events))
}

pub(crate) fn change(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    id: &ProjectAssetId,
    expected: Option<ExpectedRevision>,
    change: &AssetChange,
) -> Result<Applied, CommandError> {
    let stored = match tx.asset(id) {
        Ok(Some(stored)) => stored,
        // What cannot be read can still be deleted.
        unreadable => {
            let revision = tx.asset_revision(id)?;
            let is_expected = revision.is_some_and(|it| expected.is_some_and(|e| e.matches(it)));
            if *change == AssetChange::Delete && is_expected {
                return delete(tx, id);
            }
            unreadable?;
            return Err(not_found("project_asset", id.as_str()));
        }
    };
    let expected = expected.ok_or_else(|| {
        invalid(
            "expected_revision",
            "changing an asset needs the revision it was read at",
        )
    })?;
    if !expected.matches(stored.revision) {
        return Err(CommandError::Stale {
            current: Box::new(ProductEntity::ProjectAsset(stored)),
        });
    }

    let mut asset = stored.clone();
    let mut moved = false;
    let action = match change {
        AssetChange::Edit(AssetPatch { content, usage }) => {
            asset.usage = usage.unwrap_or(asset.usage);
            if let Some(content) = content {
                let kind = std::mem::discriminant::<AssetContent>;
                if kind(content) != kind(&stored.current.content) {
                    return Err(invalid("content", "an asset keeps its kind"));
                }
                write(context, &mut asset, checked(content)?, None);
            }
            check_usage(&asset.current.content, asset.usage)?;
            if asset.current == stored.current {
                "usage_changed"
            } else {
                "edited"
            }
        }
        AssetChange::Restore { version } => {
            let old = tx
                .asset_version(id, *version)?
                .ok_or_else(|| not_found("asset_version", &version.to_string()))?;
            write(context, &mut asset, old.content, Some(old.number));
            "restored"
        }
        AssetChange::Reorder { after } => {
            moved = reorder(tx, &mut asset, after.as_ref())?;
            "reordered"
        }
        AssetChange::Delete => return delete(tx, id),
    };
    // An asset can move and keep its number, if others shared it.
    if asset == stored && !moved {
        return Ok(applied(stored, Vec::new()));
    }
    let asset = tx.update_asset(asset, stored.revision)?;
    let events = vec![event(&asset, action)];
    Ok(applied(asset, events))
}

/// `chosen` without repetitions. What is `present` already may stay, anything else must be an
/// enabled asset of the project.
pub(crate) fn validate_choice(
    tx: &ProductTx<'_>,
    project: &ProjectId,
    chosen: &[ProjectAssetId],
    present: &[ProjectAssetId],
) -> Result<Vec<ProjectAssetId>, CommandError> {
    let mut kept: Vec<ProjectAssetId> = Vec::new();
    for id in chosen {
        if kept.contains(id) {
            continue;
        }
        if !present.contains(id) {
            let asset = tx
                .asset(id)?
                .ok_or_else(|| not_found("project_asset", id.as_str()))?;
            if asset.current.content.as_principle().is_none() {
                return Err(invalid(
                    "principle_ids",
                    "only design principles apply to a task",
                ));
            }
            if &asset.project_id != project {
                return Err(invalid(
                    "principle_ids",
                    "a task and its design principles must belong to the same project",
                ));
            }
            if asset.usage == AssetUsage::Disabled {
                return Err(refused("a disabled design principle must be enabled first"));
            }
        }
        kept.push(id.clone());
    }
    Ok(kept)
}

/// Adds a version, unless the current one says the same.
fn write(
    context: &Context<'_>,
    asset: &mut ProjectAsset,
    content: AssetContent,
    restored_from: Option<u32>,
) {
    if !content.says_the_same(&asset.current.content) {
        asset.current = version(context, asset.current.number + 1, content, restored_from);
    }
}

fn version(
    context: &Context<'_>,
    number: u32,
    content: AssetContent,
    restored_from: Option<u32>,
) -> AssetVersion {
    AssetVersion {
        number,
        content,
        author: context.actor.clone(),
        created_at: context.now,
        restored_from,
    }
}

/// `content` as it is stored, if it keeps to the limits.
fn checked(content: &AssetContent) -> Result<AssetContent, CommandError> {
    match content {
        AssetContent::DesignPrinciple(principle) => {
            checked_principle(principle).map(AssetContent::DesignPrinciple)
        }
        AssetContent::Diagram(diagram) => diagram::checked(diagram).map(AssetContent::Diagram),
    }
}

fn check_usage(content: &AssetContent, usage: AssetUsage) -> Result<(), CommandError> {
    if content.as_diagram().is_some() && usage != AssetUsage::Disabled {
        return Err(invalid(
            "usage",
            "a diagram is never given to the agent by itself",
        ));
    }
    Ok(())
}

fn checked_principle(principle: &DesignPrinciple) -> Result<DesignPrinciple, CommandError> {
    let trimmed = |text: &str| text.trim().to_owned();
    let principle = DesignPrinciple {
        title: checked_title(&principle.title)?,
        text: trimmed(&principle.text),
        scope: trimmed(&principle.scope),
        examples: trimmed(&principle.examples),
        counterexamples: trimmed(&principle.counterexamples),
    };
    if principle.text.is_empty() {
        return Err(invalid("text", "a design principle must say something"));
    }
    if principle_chars(&principle) > PRINCIPLE_MAX_CHARS {
        return Err(invalid(
            "content",
            &format!("a design principle has at most {PRINCIPLE_MAX_CHARS} characters"),
        ));
    }
    Ok(principle)
}

pub(crate) fn checked_title(title: &str) -> Result<String, CommandError> {
    let title = visible_line(title);
    match title.chars().count() {
        0 => Err(invalid("title", "a title is needed")),
        1..=ASSET_TITLE_MAX_CHARS => Ok(title),
        _ => Err(invalid(
            "title",
            &format!("a title has at most {ASSET_TITLE_MAX_CHARS} characters"),
        )),
    }
}

/// As with tasks, the others keep their revisions. Returns whether the asset moved.
fn reorder(
    tx: &ProductTx<'_>,
    asset: &mut ProjectAsset,
    after: Option<&ProjectAssetId>,
) -> Result<bool, CommandError> {
    let mut others = tx.project_assets(&asset.project_id)?;
    let from = others.iter().position(|other| other.id == asset.id);
    others.retain(|other| other.id != asset.id);
    let to = match after {
        None => 0,
        Some(after) => {
            let place = others.iter().position(|other| &other.id == after);
            place.ok_or_else(|| invalid("after", "must be another asset of the project"))? + 1
        }
    };
    if from == Some(to) {
        return Ok(false);
    }
    for (index, other) in others.iter().enumerate() {
        let place = if index < to { index } else { index + 1 } as i64;
        if other.sort_order != place {
            tx.renumber_asset(&other.id, place)?;
        }
    }
    asset.sort_order = to as i64;
    Ok(true)
}

fn delete(tx: &ProductTx<'_>, id: &ProjectAssetId) -> Result<Applied, CommandError> {
    let deleted = AppliedEvent {
        entity: ProductEntityKind::ProjectAsset,
        entity_id: id.as_str().into(),
        action: "deleted",
        revision: None,
        signals: Vec::new(),
    };
    let tasks = tx.delete_asset(id)?.into_iter();
    let unlinked = tasks.map(|(entity_id, revision)| AppliedEvent {
        entity: ProductEntityKind::Task,
        entity_id,
        action: PRINCIPLES_CHANGED,
        revision: Some(revision),
        signals: Vec::new(),
    });
    Ok(Applied {
        value: CommandValue::Deleted {
            kind: ProductEntityKind::ProjectAsset,
            id: id.as_str().into(),
        },
        events: std::iter::once(deleted).chain(unlinked).collect(),
    })
}

fn event(asset: &ProjectAsset, action: &'static str) -> AppliedEvent {
    AppliedEvent {
        entity: ProductEntityKind::ProjectAsset,
        entity_id: asset.id.as_str().into(),
        action,
        revision: Some(asset.revision),
        signals: Vec::new(),
    }
}

fn applied(asset: ProjectAsset, events: Vec<AppliedEvent>) -> Applied {
    Applied {
        value: CommandValue::Entity(Box::new(ProductEntity::ProjectAsset(asset))),
        events,
    }
}
