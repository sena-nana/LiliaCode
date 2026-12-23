//! The agent's own working checklist for a conversation, exposed as the `todo.write` tool.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use lilia_contracts::ConversationId;
use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::{
    AgentError, AgentToolDescriptor, AgentToolExecuteRequest, ToolSideEffect, ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    ToolBuilder, orchestration_runner, result_event, runtime_failure, task_payload,
    unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, RunnerContext, RunnerDescriptor, RunnerResult, Task, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeResult, SdkProtocol, map_work_batch_entries,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::HarnessError;
use crate::engine::resolve_conversation_id_for_session;

pub const TODO_WRITE_TOOL_NAME: &str = "todo.write";
pub const TODO_PLUGIN_ID: &str = "lilia.plugin.todo";
const TODO_RUNNER_ID: &str = "lilia.plugin.todo.runner";
const TODO_TOOL_PROTOCOL: &str = "lilia.todo.tool/execute@1";
const MAX_TODO_ITEMS: usize = 50;
const MAX_TODO_CHARS: usize = 300;

struct TodoToolProtocol;

impl SdkProtocol for TodoToolProtocol {
    const PROTOCOL_ID: &'static str = TODO_TOOL_PROTOCOL;
}

impl ProtocolSpec for TodoToolProtocol {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    #[serde(default)]
    pub status: TodoStatus,
}

/// Current checklist per conversation, persisted so it survives restarts and context compaction.
pub struct TodoStore {
    path: PathBuf,
    lists: RwLock<BTreeMap<String, Vec<TodoItem>>>,
}

impl TodoStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, HarnessError> {
        let path = path.into();
        let lists = if path.exists() {
            serde_json::from_str(&std::fs::read_to_string(&path)?).unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            path,
            lists: RwLock::new(lists),
        })
    }

    pub fn list(&self, conversation_id: &ConversationId) -> Vec<TodoItem> {
        self.lists
            .read()
            .ok()
            .and_then(|guard| guard.get(conversation_id.as_str()).cloned())
            .unwrap_or_default()
    }

    pub fn replace(
        &self,
        conversation_id: &ConversationId,
        items: Vec<TodoItem>,
    ) -> Result<(), HarnessError> {
        let mut guard = self
            .lists
            .write()
            .map_err(|_| HarnessError::Runtime("todo list lock poisoned".into()))?;
        if items.is_empty() {
            guard.remove(conversation_id.as_str());
        } else {
            guard.insert(conversation_id.as_str().to_owned(), items);
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(&*guard)?)?;
        Ok(())
    }

    /// Reminder for the next turn while work on the list is unfinished.
    pub(crate) fn unfinished_reminder(&self, conversation_id: &ConversationId) -> Option<String> {
        let items = self.list(conversation_id);
        if items
            .iter()
            .all(|item| item.status == TodoStatus::Completed)
        {
            return None;
        }
        let lines: Vec<String> = items
            .iter()
            .map(|item| {
                let mark = match item.status {
                    TodoStatus::Pending => ' ',
                    TodoStatus::InProgress => '~',
                    TodoStatus::Completed => 'x',
                };
                format!("- [{mark}] {}", item.content)
            })
            .collect();
        Some(format!(
            "<todo-list>\nYour current todo list (`~` = in progress). Keep it current with todo.write; drop it if the user has moved on.\n{}\n</todo-list>",
            lines.join("\n")
        ))
    }
}

pub(crate) fn todo_tool_descriptor() -> AgentToolDescriptor {
    let mut descriptor = ToolBuilder::for_protocol::<TodoToolProtocol>(
        TODO_WRITE_TOOL_NAME,
        "Replace the task's todo list. Use it for work with three or more steps: write the full list, keep exactly one item in_progress, and mark items completed as soon as they are done. Send an empty list to clear it.",
    )
    .input_schema(json!({
        "type": "object",
        "required": ["todos"],
        "properties": {
            "todos": {
                "type": "array",
                "maxItems": MAX_TODO_ITEMS,
                "items": {
                    "type": "object",
                    "required": ["content", "status"],
                    "properties": {
                        "content": { "type": "string", "description": "Short step description in the user's language" },
                        "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                    }
                }
            }
        }
    }))
    .side_effect(ToolSideEffect::None)
    .requires_approval(false)
    .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

pub(crate) fn todo_plugin(
    store: Arc<TodoStore>,
    product_store: Option<Arc<SqliteProductStore>>,
    parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
) -> PluginBuilder {
    PluginBuilder::new(TODO_PLUGIN_ID)
        .protocol::<TodoToolProtocol>()
        .runner(Box::new(TodoRunner {
            descriptor: orchestration_runner(TODO_RUNNER_ID, TODO_PLUGIN_ID)
                .accepts::<TodoToolProtocol>()
                .build(),
            store,
            product_store,
            parent_sessions,
        }))
}

struct TodoRunner {
    descriptor: RunnerDescriptor,
    store: Arc<TodoStore>,
    product_store: Option<Arc<SqliteProductStore>>,
    parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
}

impl TodoRunner {
    fn write(&self, request: &AgentToolExecuteRequest) -> Result<Value, AgentError> {
        #[derive(Deserialize)]
        struct Input {
            todos: Vec<TodoItem>,
        }
        let input: Input = serde_json::from_value(request.input.clone())
            .map_err(|err| AgentError::invalid_input(format!("invalid todo.write input: {err}")))?;
        if input.todos.len() > MAX_TODO_ITEMS {
            return Err(AgentError::invalid_input(format!(
                "at most {MAX_TODO_ITEMS} todo items are allowed"
            )));
        }
        let items: Vec<TodoItem> = input
            .todos
            .into_iter()
            .map(|item| TodoItem {
                content: item.content.trim().chars().take(MAX_TODO_CHARS).collect(),
                status: item.status,
            })
            .filter(|item| !item.content.is_empty())
            .collect();
        let conversation_id = request
            .session_id
            .as_deref()
            .and_then(|session_id| {
                resolve_conversation_id_for_session(
                    self.product_store.as_deref(),
                    self.parent_sessions.as_ref(),
                    session_id,
                )
            })
            .ok_or_else(|| AgentError::invalid_input("todo.write requires a task session"))?;
        let count = |status| items.iter().filter(|item| item.status == status).count();
        let summary = json!({
            "total": items.len(),
            "completed": count(TodoStatus::Completed),
            "in_progress": count(TodoStatus::InProgress),
        });
        self.store
            .replace(&conversation_id, items)
            .map_err(|err| AgentError::new("todo.write_failed", err.to_string()))?;
        Ok(summary)
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != TODO_TOOL_PROTOCOL {
            return Err(unsupported_protocol(TODO_PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(TODO_PLUGIN_ID, task)?;
        let output = self
            .write(&request)
            .map_err(|err| runtime_failure(TODO_PLUGIN_ID, &task.task_id, err))?;
        result_event(task.task_id.clone(), "lilia.todo.tool.executed", output)
    }
}

impl Runner for TodoRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        &self.descriptor
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        _ctx: RunnerContext,
        batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        map_work_batch_entries(&batch, |task| {
            self.run_task(task).map_err(|failure| *failure.0)
        })
    }
}
