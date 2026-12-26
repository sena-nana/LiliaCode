//! Conversation commands. Links to tasks are [`crate::TaskChange`]s.

use lilia_contracts::{ConversationId, ExpectedRevision, ProductEntity, ProductEntityKind};
use lilia_storage::ProductTx;

use crate::service::{Applied, AppliedEvent};
use crate::task::invalid;
use crate::{CommandError, CommandValue, ConversationChange, visible_line};

pub const LABEL_MAX_CHARS: usize = 32;

/// The label as it is stored, `None` if nothing is left of it. It can still be too long.
pub fn clean_label(text: &str) -> Option<String> {
    Some(visible_line(text)).filter(|label| !label.is_empty())
}

/// Upper and lower case make no difference.
pub fn same_label(one: &str, other: &str) -> bool {
    one == other || one.to_lowercase() == other.to_lowercase()
}

/// Alphabetically.
pub fn sort_labels(labels: &mut [String]) {
    labels.sort_by_cached_key(|label| (label.to_lowercase(), label.clone()));
}

pub(crate) fn change(
    tx: &ProductTx<'_>,
    id: &ConversationId,
    expected: Option<ExpectedRevision>,
    change: &ConversationChange,
) -> Result<Applied, CommandError> {
    let mut conversation = tx.conversation(id)?;
    let expected = expected.ok_or_else(|| {
        invalid(
            "expected_revision",
            "changing a conversation needs the revision it was read at",
        )
    })?;
    if !expected.matches(conversation.revision) {
        return Err(CommandError::Stale {
            current: Box::new(ProductEntity::Conversation(conversation)),
        });
    }
    let ConversationChange::SetLabels(labels) = change;
    let labels = labels_to_store(tx, &conversation.labels, labels)?;
    let mut events = Vec::new();
    if labels != conversation.labels {
        conversation.revision = tx.set_conversation_labels(id, &labels)?;
        conversation.labels = labels;
        events.push(AppliedEvent {
            entity: ProductEntityKind::Conversation,
            entity_id: id.as_str().into(),
            action: "labels_changed",
            revision: Some(conversation.revision),
            signals: Vec::new(),
        });
    }
    Ok(Applied {
        value: CommandValue::Entity(Box::new(ProductEntity::Conversation(conversation))),
        events,
    })
}

fn labels_to_store(
    tx: &ProductTx<'_>,
    stored: &[String],
    wanted: &[String],
) -> Result<Vec<String>, CommandError> {
    let in_use = tx.labels_in_use()?;
    let mut labels: Vec<String> = Vec::new();
    for label in wanted {
        // What the conversation has stays removable, whatever wrote it.
        let known = stored.iter().find(|known| *known == label);
        let label = match (known, clean_label(label)) {
            (Some(known), _) => known.clone(),
            (None, None) => continue,
            (None, Some(label)) => {
                if label.chars().count() > LABEL_MAX_CHARS {
                    return Err(invalid(
                        "labels",
                        &format!("a label has at most {LABEL_MAX_CHARS} characters"),
                    ));
                }
                let known = in_use.iter().find(|known| same_label(known, &label));
                known.cloned().unwrap_or(label)
            }
        };
        if !labels.iter().any(|other| same_label(other, &label)) {
            labels.push(label);
        }
    }
    Ok(labels)
}
