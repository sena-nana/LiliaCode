//! Finds out for every tool call and hook which conversation and turn its changes belong to.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use lilia_plugin_extensions::HookPayload;
use lilia_plugin_workspace::{WorkspaceResolver, WorkspaceSandbox};
use lilia_storage::SqliteProductStore;
use mutsuki_agent_contracts::AgentToolExecuteRequest;
use mutsuki_runtime_contracts::{CompletionBatch, WorkBatch};
use mutsuki_runtime_core::RuntimeResult;

use crate::checkpoint::{CallOwner, WorkspaceCheckpointStore, tool_targets};
use crate::conversation_tools::lock;
use crate::engine::{main_session_of, resolve_conversation_id_for_session};

pub(crate) struct ChangeRecorder {
    pub(crate) checkpoint_store: Arc<WorkspaceCheckpointStore>,
    pub(crate) workspace_root: Option<PathBuf>,
    pub(crate) workspace_resolver: Option<Arc<dyn WorkspaceResolver>>,
    pub(crate) active_turn_ids: Arc<Mutex<BTreeMap<String, String>>>,
    /// The conversation session and turn that each subagent works for.
    pub(crate) subagent_turns: Mutex<HashMap<String, (String, String)>>,
    pub(crate) product_store: Option<Arc<SqliteProductStore>>,
    pub(crate) subagent_parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
}

impl ChangeRecorder {
    pub(crate) fn sandbox_of(&self, session_id: Option<&str>) -> Option<WorkspaceSandbox> {
        // An unavailable directory must not turn into another one.
        if let Some(resolver) = &self.workspace_resolver {
            return resolver.resolve_workspace(session_id).ok();
        }
        self.workspace_root
            .as_deref()
            .and_then(|root| WorkspaceSandbox::new(root).ok())
    }

    pub(crate) fn active_turn_of(&self, session_id: &str) -> Option<String> {
        lock(&self.active_turn_ids).get(session_id).cloned()
    }

    /// The conversation turn that the work of `session_id` belongs to, and whether it is done in
    /// another directory. Subagents have no turn of their own.
    pub(crate) fn works_for(&self, session_id: &str) -> Option<((String, String), bool)> {
        if let Some(turn) = self.active_turn_of(session_id) {
            return Some(((session_id.to_owned(), turn), false));
        }
        let owner = lock(&self.subagent_turns).get(session_id)?.clone();
        let root_of = |session: &str| Some(self.sandbox_of(Some(session))?.root().to_path_buf());
        let elsewhere = root_of(&owner.0) != root_of(session_id);
        Some((owner, elsewhere))
    }

    /// The conversation turn that file changes of `session_id` belong to: a subagent that works in
    /// the parent's directory changes the parent's files, so undoing the parent's turn has to cover
    /// them. One with its own worktree has no owner.
    pub(crate) fn turn_of(&self, session_id: &str) -> Option<(String, String)> {
        let (owner, elsewhere) = self.works_for(session_id)?;
        (!elsewhere).then_some(owner)
    }

    fn owner_of(&self, session_id: &str, turn: Option<(String, String)>) -> CallOwner {
        let parents = self.subagent_parent_sessions.as_ref();
        let conversation =
            resolve_conversation_id_for_session(self.product_store.as_deref(), parents, session_id);
        CallOwner {
            conversation: conversation.map_or_else(
                || main_session_of(parents, session_id),
                |id| id.as_str().to_owned(),
            ),
            turn,
        }
    }

    pub(crate) fn run_tool(
        &self,
        batch: &WorkBatch,
        run: impl FnOnce() -> RuntimeResult<CompletionBatch>,
    ) -> RuntimeResult<CompletionBatch> {
        let request = batch.entries.first().and_then(|entry| {
            let task = batch.payload_task(entry.payload_index).ok()?;
            serde_json::from_value::<AgentToolExecuteRequest>(task.payload.clone().into()).ok()
        });
        let Some((request, session_id)) = request.and_then(|request| {
            let session_id = request.session_id.clone()?;
            Some((request, session_id))
        }) else {
            return run();
        };
        let is_command = request.name == "terminal.exec";
        if !is_command && tool_targets(&request.name, &request.input).is_empty() {
            return run();
        }
        let Some(sandbox) = self.sandbox_of(Some(&session_id)) else {
            return run();
        };
        let owner = self.owner_of(&session_id, self.turn_of(&session_id));
        if is_command {
            return self.checkpoint_store.watch_command(&sandbox, &owner, run);
        }
        let tool = (request.name.as_str(), &request.input);
        self.checkpoint_store
            .watch_tool(&sandbox, &owner, tool, || {
                let result = run();
                let is_done = result
                    .as_ref()
                    .is_ok_and(|batch| batch.results.iter().all(|entry| entry.error.is_none()));
                (result, is_done)
            })
    }

    /// The event can come when its turn is no longer active.
    pub(crate) fn run_hook(&self, event: &HookPayload, run: &mut dyn FnMut()) {
        let (session_id, turn_id) = (event.session_id.as_deref(), event.turn_id.as_deref());
        let watched = session_id.and_then(|session_id| {
            let ended = || Some((session_id.to_owned(), turn_id?.to_owned()));
            let turn = self.turn_of(session_id).or_else(ended)?;
            Some((
                self.sandbox_of(Some(session_id))?,
                self.owner_of(session_id, Some(turn)),
            ))
        });
        match watched {
            Some((sandbox, owner)) => {
                let call = event.tool_name.as_deref().zip(event.tool_input.as_ref());
                let targets = call.map_or_else(Vec::new, |(name, input)| tool_targets(name, input));
                self.checkpoint_store
                    .watch_hook(&sandbox, &owner, &targets, run);
            }
            None => run(),
        }
    }
}
