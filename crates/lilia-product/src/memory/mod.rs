//! Commands on memories. Agents only ever add some; what is there is changed by the user alone, and
//! what a memory says only by a new version.

mod likeness;
mod upkeep;

use lilia_contracts::{
    Actor, ExpectedRevision, MemoryAuthor, MemoryContent, MemoryFeedback, MemoryId, MemoryScope,
    MemoryState, MemoryVersion, MergedMemory, ProductEntity, ProductEntityKind, ProductMemory,
    ProductRevision,
};
use lilia_storage::ProductTx;

pub use likeness::{MemoryLikeness, memory_likeness, memory_words, topic_words};
pub use upkeep::{
    MEMORIES_COMPARED, MEMORY_UNUSED_DAYS, MemoryPair, MemoryPairs, are_kept_apart,
    is_memory_unused, memory_pairs, memory_use_unknown_since,
};

use crate::service::{Applied, AppliedEvent, Context, forget_memory};
use crate::task::{invalid, not_found, refused};
use crate::{
    CommandError, CommandValue, MemoryChange, MemoryMerge, MemoryPatch, MemoryPlace, NewMemory,
    visible_line,
};

pub const MEMORY_TITLE_MAX_CHARS: usize = 200;
pub const MEMORY_MAX_CHARS: usize = 400;
/// How many memories go with one message at most.
pub const MEMORIES_PER_MESSAGE: usize = 8;

/// Versions of a memory, the newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryVersions {
    pub items: Vec<MemoryVersion>,
    /// There are more below the last one.
    pub has_older: bool,
}

pub(crate) fn create(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    new: &NewMemory,
) -> Result<Applied, CommandError> {
    let author = match context.actor {
        _ if new.is_extracted => MemoryAuthor::AutoExtracted,
        Actor::Agent { .. } | Actor::Workflow { .. } => MemoryAuthor::Agent,
        Actor::User | Actor::Remote { .. } => MemoryAuthor::Manual,
    };
    let version = MemoryVersion {
        conversation_id: new.source.clone(),
        ..version(context, 1, checked(&new.content, None)?, author)
    };
    let mut memory = ProductMemory {
        id: MemoryId::new(format!("mem-{}", uuid::Uuid::new_v4()))?,
        scope: MemoryScope::Global,
        project_id: None,
        conversation_id: None,
        content: version.content.clone(),
        version: version.number,
        origin: author,
        state: MemoryState::Active,
        always: new.always,
        feedback: MemoryFeedback::None,
        merged_into: None,
        kept_apart: Vec::new(),
        provided_count: 0,
        last_provided_at: None,
        counted_since: context.now,
        kept_at: None,
        created_at: context.now,
        updated_at: context.now,
        revision: ProductRevision::INITIAL,
    };
    put(tx, &mut memory, &new.place)?;
    if author != MemoryAuthor::Manual {
        let others = tx.memories_of(
            memory.scope,
            memory.project_id.as_ref(),
            memory.conversation_id.as_ref(),
        )?;
        let same = others
            .into_iter()
            .filter(|other| {
                let (other, own) = (&other.content, &memory.content);
                // The title of an extracted memory is only made from its text.
                likeness::says_the_same(&other.text, &own.text)
                    && (new.is_extracted || likeness::says_the_same(&other.title, &own.title))
            })
            .min_by_key(|other| other.state != MemoryState::Active);
        if let Some(same) = same {
            return Ok(applied(same, Vec::new()));
        }
    }
    tx.insert_memory(&memory, &version)?;
    let events = vec![event(&memory, "created")];
    Ok(applied(memory, events))
}

pub(crate) fn change(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    id: &MemoryId,
    expected: Option<ExpectedRevision>,
    change: &MemoryChange,
) -> Result<Applied, CommandError> {
    let author = author_of_changes(context)?;
    let expected = expected.ok_or_else(|| {
        invalid(
            "expected_revision",
            "changing a memory needs the revision it was read at",
        )
    })?;
    let stored = read(tx, id, expected)?;

    let mut memory = stored.clone();
    let mut written = None;
    let action = match change {
        MemoryChange::Edit(MemoryPatch {
            content,
            place,
            always,
            feedback,
        }) => {
            if let Some(content) = content {
                let content = checked(content, Some(&stored.content))?;
                written = Some(version(context, stored.version + 1, content, author));
            }
            if let Some(place) = place {
                put(tx, &mut memory, place)?;
            }
            memory.always = always.unwrap_or(memory.always);
            memory.feedback = feedback.unwrap_or(memory.feedback);
            "edited"
        }
        MemoryChange::Restore { version: number } => {
            let old = tx
                .memory_version(id, *number)?
                .ok_or_else(|| not_found("memory_version", &number.to_string()))?;
            written = Some(MemoryVersion {
                restored_from: Some(old.number),
                ..version(context, stored.version + 1, old.content, author)
            });
            "restored"
        }
        MemoryChange::SetState(state) => {
            memory.state = *state;
            if *state != MemoryState::Archived {
                memory.merged_into = None;
            }
            "state_changed"
        }
        MemoryChange::KeepApart(others) => {
            for other in others {
                if other != id && !memory.kept_apart.contains(other) {
                    tx.memory(other)?
                        .ok_or_else(|| not_found("memory", other.as_str()))?;
                    memory.kept_apart.push(other.clone());
                }
            }
            "kept_apart"
        }
        MemoryChange::KeepUnused => {
            memory.kept_at = Some(context.now);
            "kept"
        }
        MemoryChange::Delete => return delete(tx, id),
    };
    let written = written.filter(|version| version.content != stored.content);
    if memory == stored && written.is_none() {
        return Ok(applied(stored, Vec::new()));
    }
    if place_of(&memory) != place_of(&stored) {
        memory.updated_at = context.now;
    }
    let memory = tx.update_memory(memory, stored.revision, written.as_ref())?;
    let events = vec![event(&memory, action)];
    Ok(applied(memory, events))
}

pub(crate) fn merge(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    expected: Option<ExpectedRevision>,
    merge: &MemoryMerge,
) -> Result<Applied, CommandError> {
    let author = author_of_changes(context)?;
    let expected = expected.ok_or_else(|| {
        invalid(
            "expected_revision",
            "merging memories needs the revision of the one that stays",
        )
    })?;
    if merge.others.is_empty() {
        return Err(invalid("others", "there is nothing to merge"));
    }
    let kept = read(tx, &merge.keep, expected)?;
    if kept.state != MemoryState::Active {
        return Err(refused("only an active memory can take in others"));
    }
    let mut merged = Vec::new();
    let mut changed = Vec::new();
    for (id, expected) in &merge.others {
        if id == &merge.keep || merged.iter().any(|one: &MergedMemory| &one.id == id) {
            return Err(invalid("others", "a memory can only be merged once"));
        }
        let mut other = read(tx, id, *expected)?;
        if other.state == MemoryState::Archived {
            return Err(refused("an archived memory cannot be merged"));
        }
        if place_of(&other) != place_of(&kept) {
            return Err(refused("memories of different places cannot be merged"));
        }
        merged.push(MergedMemory {
            id: id.clone(),
            state: other.state,
            project_id: other.project_id.clone(),
        });
        other.state = MemoryState::Archived;
        other.merged_into = Some(merge.keep.clone());
        let before = other.revision;
        changed.push(tx.update_memory(other, before, None)?);
    }
    let content = checked(&merge.content, Some(&kept.content))?;
    let written = MemoryVersion {
        merged,
        ..version(context, kept.version + 1, content, author)
    };
    let before = kept.revision;
    let kept = tx.update_memory(kept, before, Some(&written))?;
    let events = std::iter::once(event(&kept, "merged"))
        .chain(changed.iter().map(|other| event(other, "state_changed")))
        .collect();
    Ok(applied(kept, events))
}

/// What has been changed since is left alone, piece by piece. Newer merges have to be undone first.
pub(crate) fn undo_merge(
    tx: &ProductTx<'_>,
    context: &Context<'_>,
    id: &MemoryId,
    number: u32,
) -> Result<Applied, CommandError> {
    let author = author_of_changes(context)?;
    let mut kept = tx
        .memory(id)?
        .ok_or_else(|| not_found("memory", id.as_str()))?;
    let merge = tx
        .memory_version(id, number)?
        .filter(|version| !version.merged.is_empty())
        .ok_or_else(|| not_found("memory_merge", &number.to_string()))?;
    // A merge can be undone in one step after the newer ones: its content is back then.
    let mut same_as = kept.version;
    for newer in (number + 1..=kept.version).rev() {
        let Some(newer) = tx.memory_version(id, newer)? else {
            continue;
        };
        for one in &newer.merged {
            if still_merged(tx, id, one)?.is_some() {
                return Err(refused("a newer merge has to be undone first"));
            }
        }
        if newer.number == same_as {
            same_as = newer.restored_from.unwrap_or(same_as);
        }
    }
    let mut restored = Vec::new();
    for one in merge.merged {
        let Some(mut other) = still_merged(tx, id, &one)? else {
            continue;
        };
        other.state = one.state;
        // It was meant for the conversations of a project that is gone, not for those of the
        // project it was moved to.
        if other.state == MemoryState::Active
            && other.scope == MemoryScope::Project
            && let Some(project) = one.project_id
            && tx.project(&project)?.is_none()
        {
            other.state = MemoryState::Disabled;
        }
        other.merged_into = None;
        let before = other.revision;
        restored.push(tx.update_memory(other, before, None)?);
    }
    let previous = tx.memory_version(id, number - 1)?;
    let mut content_restored = false;
    let mut events: Vec<AppliedEvent> = Vec::new();
    let is_unchanged = kept.version == number || (same_as == number && !restored.is_empty());
    if is_unchanged && let Some(previous) = previous {
        let written = MemoryVersion {
            restored_from: Some(previous.number),
            ..version(context, kept.version + 1, previous.content, author)
        };
        let before = kept.revision;
        kept = tx.update_memory(kept, before, Some(&written))?;
        events.push(event(&kept, "merge_undone"));
        content_restored = true;
    }
    if events.is_empty() && restored.is_empty() {
        return Err(refused("the merge is already undone"));
    }
    events.extend(restored.iter().map(|other| event(other, "state_changed")));
    Ok(Applied {
        value: CommandValue::MergeUndone {
            kept: Box::new(ProductEntity::Memory(kept)),
            restored: restored.into_iter().map(ProductEntity::Memory).collect(),
            content_restored,
        },
        events,
    })
}

/// What `one` says if it is still archived because of a merge into `id`.
fn still_merged(
    tx: &ProductTx<'_>,
    id: &MemoryId,
    one: &MergedMemory,
) -> Result<Option<ProductMemory>, CommandError> {
    let other = tx.memory(&one.id)?;
    Ok(other.filter(|it| it.state == MemoryState::Archived && it.merged_into.as_ref() == Some(id)))
}

fn delete(tx: &ProductTx<'_>, id: &MemoryId) -> Result<Applied, CommandError> {
    let deleted = AppliedEvent {
        entity: ProductEntityKind::Memory,
        entity_id: id.as_str().into(),
        action: "deleted",
        revision: None,
        signals: Vec::new(),
    };
    forget_memory(tx, id)?;
    let unlinked = tx
        .delete_memory(id)?
        .into_iter()
        .map(|(entity_id, revision)| AppliedEvent {
            entity: ProductEntityKind::Memory,
            entity_id,
            action: "state_changed",
            revision: Some(revision),
            signals: Vec::new(),
        });
    Ok(Applied {
        value: CommandValue::Deleted {
            kind: ProductEntityKind::Memory,
            id: id.as_str().into(),
        },
        events: std::iter::once(deleted).chain(unlinked).collect(),
    })
}

/// Whoever is not the user may not change what the user relies on.
fn author_of_changes(context: &Context<'_>) -> Result<MemoryAuthor, CommandError> {
    match context.actor {
        Actor::User | Actor::Remote { .. } => Ok(MemoryAuthor::Manual),
        Actor::Agent { .. } | Actor::Workflow { .. } => {
            Err(refused("only the user can change a memory"))
        }
    }
}

fn read(
    tx: &ProductTx<'_>,
    id: &MemoryId,
    expected: ExpectedRevision,
) -> Result<ProductMemory, CommandError> {
    let stored = tx
        .memory(id)?
        .ok_or_else(|| not_found("memory", id.as_str()))?;
    if expected.matches(stored.revision) {
        Ok(stored)
    } else {
        Err(CommandError::Stale {
            current: Box::new(ProductEntity::Memory(stored)),
        })
    }
}

fn put(
    tx: &ProductTx<'_>,
    memory: &mut ProductMemory,
    place: &MemoryPlace,
) -> Result<(), CommandError> {
    (memory.scope, memory.project_id, memory.conversation_id) = match place {
        MemoryPlace::Global => (MemoryScope::Global, None, None),
        MemoryPlace::Project(id) => {
            tx.project(id)?
                .ok_or_else(|| not_found("project", id.as_str()))?;
            (MemoryScope::Project, Some(id.clone()), None)
        }
        MemoryPlace::Conversation(id) => {
            let conversation = tx
                .conversation_link(id)?
                .ok_or_else(|| not_found("conversation", id.as_str()))?;
            let project = Some(conversation.project_id);
            (MemoryScope::Conversation, project, Some(id.clone()))
        }
    };
    Ok(())
}

fn place_of(memory: &ProductMemory) -> impl PartialEq + '_ {
    (memory.scope, &memory.project_id, &memory.conversation_id)
}

fn version(
    context: &Context<'_>,
    number: u32,
    content: MemoryContent,
    author: MemoryAuthor,
) -> MemoryVersion {
    MemoryVersion {
        number,
        content,
        author,
        conversation_id: None,
        created_at: context.now,
        restored_from: None,
        merged: Vec::new(),
    }
}

/// `content` as it is stored. What it has in common with `before` need not keep to the limits:
/// older homes have longer texts.
fn checked(
    content: &MemoryContent,
    before: Option<&MemoryContent>,
) -> Result<MemoryContent, CommandError> {
    let mut tags: Vec<String> = content
        .tags
        .iter()
        .map(|tag| visible_line(tag).to_lowercase())
        .filter(|tag| !tag.is_empty())
        .collect();
    tags.sort();
    tags.dedup();
    let content = MemoryContent {
        title: visible_line(&content.title),
        text: content.text.trim().to_owned(),
        tags,
    };
    if content.title.is_empty() {
        return Err(invalid("title", "a memory needs a title"));
    }
    if content.text.is_empty() {
        return Err(invalid("text", "a memory must say something"));
    }
    let is_new = |text: &str, before: Option<&String>| before.is_none_or(|it| it.trim() != text);
    if content.title.chars().count() > MEMORY_TITLE_MAX_CHARS
        && is_new(&content.title, before.map(|it| &it.title))
    {
        return Err(invalid(
            "title",
            &format!("a title has at most {MEMORY_TITLE_MAX_CHARS} characters"),
        ));
    }
    if content.text.chars().count() > MEMORY_MAX_CHARS
        && is_new(&content.text, before.map(|it| &it.text))
    {
        return Err(invalid(
            "text",
            &format!("a memory has at most {MEMORY_MAX_CHARS} characters"),
        ));
    }
    Ok(content)
}

fn event(memory: &ProductMemory, action: &'static str) -> AppliedEvent {
    AppliedEvent {
        entity: ProductEntityKind::Memory,
        entity_id: memory.id.as_str().into(),
        action,
        revision: Some(memory.revision),
        signals: Vec::new(),
    }
}

fn applied(memory: ProductMemory, events: Vec<AppliedEvent>) -> Applied {
    Applied {
        value: CommandValue::Entity(Box::new(ProductEntity::Memory(memory))),
        events,
    }
}
