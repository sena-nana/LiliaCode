use serde::{Deserialize, Serialize};

use crate::{AgentSessionRef, ExpectedRevision, ProductError, TaskEvent, TaskId, WorkflowRunId};

/// Who caused a change. The host fills it in; no input from a model or a client may choose it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum Actor {
    User,
    Agent { session: AgentSessionRef },
    Workflow { run: WorkflowRunId },
    Remote { device_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    pub fn new(value: impl Into<String>) -> Result<Self, ProductError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(ProductError::InvalidInput {
                field: "idempotency_key".into(),
                message: "idempotency_key must not be empty".into(),
            });
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductCommandMeta {
    pub command_id: String,
    pub idempotency_key: IdempotencyKey,
    pub expected_revision: Option<ExpectedRevision>,
    /// Ignored when read from JSON, so that a caller outside the host cannot name an actor.
    #[serde(skip_deserializing)]
    pub actor: Option<Actor>,
}

impl ProductCommandMeta {
    pub fn create(
        command_id: impl Into<String>,
        idempotency_key: IdempotencyKey,
    ) -> Result<Self, ProductError> {
        let command_id = command_id.into();
        if command_id.trim().is_empty() {
            return Err(ProductError::InvalidInput {
                field: "command_id".into(),
                message: "command_id must not be empty".into(),
            });
        }
        Ok(Self {
            command_id,
            idempotency_key,
            expected_revision: None,
            actor: None,
        })
    }

    pub fn update(
        command_id: impl Into<String>,
        idempotency_key: IdempotencyKey,
        expected_revision: ExpectedRevision,
    ) -> Result<Self, ProductError> {
        let mut meta = Self::create(command_id, idempotency_key)?;
        meta.expected_revision = Some(expected_revision);
        Ok(meta)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProductEventSequence(u64);

impl ProductEventSequence {
    pub const ORIGIN: Self = Self(0);

    pub fn new(value: u64) -> Self {
        Self(value)
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductCommandResult<T> {
    pub command_id: String,
    pub event_sequence: ProductEventSequence,
    pub value: T,
    pub duplicate: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductEvent {
    pub sequence: ProductEventSequence,
    pub command_id: String,
    pub entity: String,
    pub entity_id: String,
    pub action: String,
    pub revision: Option<u64>,
    /// `None` for events recorded before actors were.
    #[serde(default)]
    pub actor: Option<Actor>,
    /// Unix epoch milliseconds. `None` for events recorded before times were.
    #[serde(default)]
    pub occurred_at: Option<i64>,
    /// The workflow run whose step led to this event.
    #[serde(default)]
    pub caused_by_run: Option<WorkflowRunId>,
    /// What the change means for tasks beyond the entity it is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<TaskSignal>,
}

/// Something workflows can wait for happened to a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSignal {
    pub task_id: TaskId,
    pub event: TaskEvent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageRequest {
    pub after: Option<ProductEventSequence>,
    pub limit: u32,
}

impl Default for PageRequest {
    fn default() -> Self {
        Self {
            after: None,
            limit: 100,
        }
    }
}

impl PageRequest {
    pub fn normalized_limit(&self) -> usize {
        self.limit.clamp(1, 500) as usize
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<ProductEventSequence>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_read_from_json_never_carries_an_actor() {
        let mut meta =
            ProductCommandMeta::create("command-1", IdempotencyKey::new("key-1").unwrap()).unwrap();
        meta.actor = Some(Actor::User);
        let wire = serde_json::to_value(&meta).unwrap();
        assert_eq!(wire["actor"], serde_json::json!({ "kind": "user" }));

        let read: ProductCommandMeta = serde_json::from_value(wire).unwrap();

        assert_eq!(read.command_id, "command-1");
        assert_eq!(read.actor, None);
    }
}
