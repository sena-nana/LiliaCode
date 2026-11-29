use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use lilia_contracts::{ProductError, ProductTask, ProductTaskStatus, TaskId};
use lilia_plugin_remote::{
    RemoteBridgeHandle, RemoteCommandHandler, RemoteControlManager, RemoteError, start_bridge,
};
use lilia_storage::{LiliaDataPaths, SqliteProductStore};
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentPermissionMode, AgentRunStatus, PermissionDecision,
    PermissionDecisionKind,
};
use mutsuki_runtime_host::PluginScopeManager;
use serde_json::{Value, json};

use crate::HarnessError;
use crate::engine::LiliaAgentEngine;
use crate::mode::LiliaMode;
use crate::profile_store::load_profile_spec;
use crate::provider_config::load_provider_profiles;
use crate::task_bridge::LiliaTaskBridge;
use crate::trajectory::pending_approvals_from_events;

#[derive(Clone, Debug)]
pub(crate) struct SharedHarnessMode {
    pub active_mode: LiliaMode,
    pub profile_id: String,
    pub default_permission_mode: AgentPermissionMode,
}

/// Real PC-authoritative [`RemoteCommandHandler`] wired to `ProductRepository`,
/// [`LiliaAgentEngine`], `SqliteSessionPersistence`, provider config, and mode profiles.
pub struct HarnessRemoteCommandHandler {
    paths: LiliaDataPaths,
    product_store: Arc<SqliteProductStore>,
    engine: Arc<LiliaAgentEngine>,
    scope_manager: PluginScopeManager,
    shared_mode: Arc<Mutex<SharedHarnessMode>>,
}

impl HarnessRemoteCommandHandler {
    pub(crate) fn new(
        paths: LiliaDataPaths,
        product_store: Arc<SqliteProductStore>,
        engine: Arc<LiliaAgentEngine>,
        scope_manager: PluginScopeManager,
        shared_mode: Arc<Mutex<SharedHarnessMode>>,
    ) -> Self {
        Self {
            paths,
            product_store,
            engine,
            scope_manager,
            shared_mode,
        }
    }

    fn current_mode(&self) -> Result<SharedHarnessMode, RemoteError> {
        self.shared_mode
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| RemoteError::internal("shared harness mode lock poisoned"))
    }

    fn task_bridge<'a>(&'a self, mode: &'a SharedHarnessMode) -> LiliaTaskBridge<'a> {
        LiliaTaskBridge::new(
            self.product_store.as_ref(),
            self.engine.as_ref(),
            mode.profile_id.as_str(),
            mode.default_permission_mode,
        )
    }

    fn project_names(&self) -> Result<BTreeMap<String, String>, RemoteError> {
        let projects = self
            .product_store
            .list_projects()
            .map_err(product_to_remote_error)?;
        Ok(projects
            .into_iter()
            .map(|project| (project.id.as_str().to_owned(), project.name))
            .collect())
    }

    fn bound_session_events(
        &self,
        task_id: &TaskId,
    ) -> Result<Option<(String, Vec<AgentEventEnvelope>)>, RemoteError> {
        let bindings = self
            .product_store
            .list_bindings_for_task(task_id)
            .map_err(product_to_remote_error)?;
        let Some(binding) = bindings.first() else {
            return Ok(None);
        };
        let session = self
            .engine
            .get_session(binding.agent_session.as_str())
            .map_err(harness_to_remote_error)?;
        Ok(Some((session.session_id, session.events)))
    }

    fn handle_tasks_list(&self, request: &Value) -> Result<Value, RemoteError> {
        let limit = request
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(80, |value| usize::try_from(value).unwrap_or(80))
            .clamp(1, 500);
        let project_names = self.project_names()?;
        let tasks = self
            .product_store
            .list_tasks()
            .map_err(product_to_remote_error)?;
        let encoded_tasks: Vec<Value> = tasks
            .iter()
            .filter(|task| !task.archived)
            .take(limit)
            .map(|task| serialize_task_summary(task, &project_names))
            .collect();
        Ok(json!({
            "type": "tasks.list",
            "tasks": encoded_tasks,
        }))
    }

    fn handle_tasks_get(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let task = self
            .product_store
            .get_task(&task_id)
            .map_err(product_to_remote_error)?;
        let project_names = self.project_names()?;
        let bound = self.bound_session_events(&task_id)?;
        let (phase, process_session_id) = match bound {
            Some((session_id, events)) => {
                let phase = if !pending_approvals_from_events(&events).is_empty() {
                    "waiting_approval"
                } else {
                    task_status_str(task.status)
                };
                (phase, Some(session_id))
            }
            None => (task_status_str(task.status), None),
        };
        Ok(json!({
            "type": "tasks.get",
            "task": serialize_task_summary(&task, &project_names),
            "runtime": {
                "phase": phase,
                "processSessionId": process_session_id,
            },
        }))
    }

    fn handle_provider_status(&self) -> Result<Value, RemoteError> {
        let ready = self.engine.has_registered_provider();
        let profiles = load_provider_profiles(&self.paths).map_err(harness_to_remote_error)?;
        let backend = profiles
            .iter()
            .find(|profile| profile.is_default)
            .or_else(|| profiles.first())
            .map(|profile| profile.protocol_family.clone())
            .unwrap_or_else(|| {
                if ready {
                    "mutsuki-harness".to_owned()
                } else {
                    "unconfigured".to_owned()
                }
            });
        let mode = self.current_mode()?;
        Ok(json!({
            "type": "provider.status",
            "backend": backend,
            "ready": ready,
            "activeMode": mode.active_mode.as_str(),
            "providerCount": profiles.len(),
        }))
    }

    fn handle_connection_resume(&self, device_id: &str, request: &Value) -> Value {
        let endpoint_matches = request
            .get("androidEndpointId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .is_none_or(|id| id == device_id);
        if endpoint_matches {
            json!({
                "type": "connection.resume",
                "accepted": true,
                "peer": { "id": device_id },
            })
        } else {
            json!({
                "type": "connection.resume",
                "accepted": false,
                "peer": Value::Null,
            })
        }
    }

    fn handle_timeline_snapshot(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let _ = self
            .product_store
            .get_task(&task_id)
            .map_err(product_to_remote_error)?;
        let limit = request
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(80, |value| usize::try_from(value).unwrap_or(80))
            .clamp(1, 500);
        let direction = request
            .get("direction")
            .and_then(Value::as_str)
            .unwrap_or("latest");
        let cursor = request
            .get("cursor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let events = self
            .bound_session_events(&task_id)?
            .map(|(_, envs)| project_remote_timeline_events(&envs))
            .unwrap_or_default();

        let filtered: Vec<&RemoteTimelineEvent> = match (direction, cursor) {
            ("before", Some(raw_cursor)) => {
                let before_seq = raw_cursor.parse::<u64>().map_err(|_| {
                    RemoteError::invalid_request(format!("invalid timeline cursor `{raw_cursor}`"))
                })?;
                events
                    .iter()
                    .filter(|item| item.sequence < before_seq)
                    .collect()
            }
            _ => events.iter().collect(),
        };

        let total_filtered = filtered.len();
        let start = total_filtered.saturating_sub(limit);
        let page_slice = &filtered[start..];
        let before_cursor = page_slice.first().map(|item| item.sequence.to_string());
        let after_cursor = page_slice.last().map(|item| item.sequence.to_string());
        let has_more_before = page_slice
            .first()
            .is_some_and(|first| events.iter().any(|item| item.sequence < first.sequence));
        let has_more_after = page_slice
            .last()
            .is_some_and(|last| events.iter().any(|item| item.sequence > last.sequence));

        Ok(json!({
            "type": "timeline.snapshot",
            "taskId": task_id.as_str(),
            "events": page_slice.iter().map(|item| &item.json).collect::<Vec<_>>(),
            "page": {
                "beforeCursor": before_cursor,
                "afterCursor": after_cursor,
                "hasMoreBefore": has_more_before,
                "hasMoreAfter": has_more_after,
            },
        }))
    }

    fn handle_timeline_subscribe(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let _ = self
            .product_store
            .get_task(&task_id)
            .map_err(product_to_remote_error)?;
        let after_event_id = request
            .get("afterEventId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let events = self
            .bound_session_events(&task_id)?
            .map(|(_, envs)| project_remote_timeline_events(&envs))
            .unwrap_or_default();

        let slice: &[RemoteTimelineEvent] = if let Some(after_id) = after_event_id {
            if let Some(pos) = events
                .iter()
                .position(|item| item.id == after_id || item.sequence.to_string() == after_id)
            {
                &events[pos + 1..]
            } else if let Ok(seq) = after_id.parse::<u64>() {
                let first_gt = events
                    .iter()
                    .position(|item| item.sequence > seq)
                    .unwrap_or(events.len());
                &events[first_gt..]
            } else {
                &events[..]
            }
        } else {
            &events[..]
        };

        let before_cursor = slice.first().map(|item| item.sequence.to_string());
        let after_cursor = slice.last().map(|item| item.sequence.to_string());
        let has_more_before = slice
            .first()
            .is_some_and(|first| events.iter().any(|item| item.sequence < first.sequence));

        Ok(json!({
            "type": "timeline.subscribe",
            "taskId": task_id.as_str(),
            "events": slice.iter().map(|item| &item.json).collect::<Vec<_>>(),
            "page": {
                "beforeCursor": before_cursor,
                "afterCursor": after_cursor,
                "hasMoreBefore": has_more_before,
                "hasMoreAfter": false,
            },
        }))
    }

    fn handle_interaction_pending(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let _ = self
            .product_store
            .get_task(&task_id)
            .map_err(product_to_remote_error)?;
        let interactions: Vec<Value> = self
            .bound_session_events(&task_id)?
            .map(|(_, events)| {
                pending_approvals_from_events(&events)
                    .into_iter()
                    .map(|req| {
                        json!({
                            "taskId": task_id.as_str(),
                            "requestId": req.action_id,
                            "kind": "permission_approval",
                            "backend": "mutsuki-harness",
                            "payload": {
                                "title": format!("Approve {}", req.tool),
                                "description": req.summary,
                                "toolName": req.tool,
                                "turnId": req.turn_id,
                                "actionId": req.action_id,
                                "version": req.version,
                                "sideEffect": req.side_effect,
                            },
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(json!({
            "type": "interaction.pending",
            "taskId": task_id.as_str(),
            "interactions": interactions,
        }))
    }

    fn handle_interaction_respond(&self, request: &Value) -> Result<Value, RemoteError> {
        let payload = request.get("response").unwrap_or(request);
        let task_id = parse_task_id(payload, "taskId")?;
        let request_id = required_non_empty_str(payload, "requestId")?;
        let approve = parse_interaction_approval(payload)?;

        let (_, events) = self
            .bound_session_events(&task_id)?
            .ok_or_else(|| RemoteError::not_found(format!("task `{task_id}` has no session")))?;
        let pending = pending_approvals_from_events(&events);
        let approval_req = pending
            .into_iter()
            .find(|req| {
                req.action_id == request_id
                    || format!("{}:{}:{}", req.turn_id, req.action_id, req.version) == request_id
            })
            .ok_or_else(|| {
                RemoteError::not_found(format!(
                    "pending interaction `{request_id}` not found for task `{task_id}`"
                ))
            })?;

        let decision = PermissionDecision {
            session_id: approval_req.session_id,
            turn_id: approval_req.turn_id.clone(),
            action_id: approval_req.action_id,
            version: approval_req.version,
            decision: if approve {
                PermissionDecisionKind::Approved
            } else {
                PermissionDecisionKind::Rejected
            },
        };
        let mode = self.current_mode()?;
        let result = self
            .task_bridge(&mode)
            .submit_task_approval(&task_id, &approval_req.turn_id, vec![decision])
            .map_err(harness_to_remote_error)?;

        Ok(json!({
            "type": "interaction.respond",
            "accepted": true,
            "taskId": task_id.as_str(),
            "requestId": request_id,
            "status": run_status_str(&result.status),
        }))
    }

    fn handle_chat_send(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let content = required_non_empty_str(request, "content")?;
        let mode = self.current_mode()?;
        let bridge = self.task_bridge(&mode);
        let session = bridge
            .ensure_task_session(&task_id)
            .map_err(harness_to_remote_error)?;
        let result = bridge
            .run_task_prompt(&task_id, &content)
            .map_err(harness_to_remote_error)?;
        Ok(json!({
            "type": "chat.send",
            "accepted": true,
            "taskId": task_id.as_str(),
            "sessionId": session.session_id,
            "status": run_status_str(&result.status),
        }))
    }

    fn handle_chat_interrupt(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let _ = self
            .product_store
            .get_task(&task_id)
            .map_err(product_to_remote_error)?;
        let bindings = self
            .product_store
            .list_bindings_for_task(&task_id)
            .map_err(product_to_remote_error)?;
        let interrupted = if let Some(binding) = bindings.first() {
            self.engine
                .interrupt_session(binding.agent_session.as_str())
                .map_err(harness_to_remote_error)?
        } else {
            false
        };
        Ok(json!({
            "type": "chat.interrupt",
            "accepted": true,
            "taskId": task_id.as_str(),
            "interrupted": interrupted,
        }))
    }

    fn handle_harness_status(&self) -> Result<Value, RemoteError> {
        let projects = self
            .product_store
            .list_projects()
            .map_err(product_to_remote_error)?;
        let tasks = self
            .product_store
            .list_tasks()
            .map_err(product_to_remote_error)?;
        let session_count = self
            .engine
            .persistence()
            .session_count()
            .map_err(harness_to_remote_error)?;
        let mode = self.current_mode()?;
        let browser = self.engine.browser_sessions();
        Ok(json!({
            "type": "harness.status",
            "homeDir": self.paths.home().display().to_string(),
            "productDb": self.paths.product_db().display().to_string(),
            "activeMode": mode.active_mode.as_str(),
            "profileId": mode.profile_id,
            "activeScopeCount": self.scope_manager.snapshots().len(),
            "projectCount": projects.len(),
            "taskCount": tasks.len(),
            "sessionCount": session_count,
            "hasRegisteredProvider": self.engine.has_registered_provider(),
            "browserAvailable": browser.is_available(),
            "browserBackend": browser.backend_name(),
        }))
    }

    fn handle_harness_mode_switch(&self, request: &Value) -> Result<Value, RemoteError> {
        let mode_str = required_non_empty_str(request, "mode")?;
        let mode = LiliaMode::from_str_id(&mode_str).ok_or_else(|| {
            RemoteError::invalid_request(format!("unknown harness mode `{mode_str}`"))
        })?;
        let spec = load_profile_spec(&self.paths, mode).map_err(harness_to_remote_error)?;
        let compiled = spec
            .compile_agent_profile()
            .map_err(|err| RemoteError::internal(err.message))?;
        self.engine
            .configure_profile(&compiled)
            .map_err(harness_to_remote_error)?;

        let mut guard = self
            .shared_mode
            .lock()
            .map_err(|_| RemoteError::internal("shared harness mode lock poisoned"))?;
        guard.active_mode = mode;
        guard.profile_id = compiled.profile_id.clone();
        guard.default_permission_mode = mode.capabilities().default_permission_mode;

        Ok(json!({
            "type": "harness.mode.switch",
            "activeMode": mode.as_str(),
            "profileId": compiled.profile_id,
            "capabilities": mode.capabilities(),
        }))
    }

    fn handle_harness_trajectory_read(&self, request: &Value) -> Result<Value, RemoteError> {
        let view = if let Some(raw_task) = optional_non_empty_str(request, "taskId") {
            let task_id = TaskId::new(raw_task).map_err(product_to_remote_error)?;
            let mode = self.current_mode()?;
            self.task_bridge(&mode)
                .task_trajectory(&task_id)
                .map_err(harness_to_remote_error)?
        } else if let Some(session_id) = optional_non_empty_str(request, "sessionId") {
            self.engine
                .trajectory(&session_id)
                .map_err(harness_to_remote_error)?
        } else {
            return Err(RemoteError::invalid_request(
                "harness.trajectory.read requires `taskId` or `sessionId`",
            ));
        };

        Ok(json!({
            "type": "harness.trajectory.read",
            "trajectory": view,
        }))
    }

    fn handle_harness_subagents_read(&self, request: &Value) -> Result<Value, RemoteError> {
        let subagents = if let Some(raw_task) = optional_non_empty_str(request, "taskId") {
            let task_id = TaskId::new(raw_task).map_err(product_to_remote_error)?;
            let mode = self.current_mode()?;
            self.task_bridge(&mode)
                .task_subagents(&task_id)
                .map_err(harness_to_remote_error)?
        } else if let Some(session_id) = optional_non_empty_str(request, "sessionId") {
            self.engine
                .subagents(&session_id)
                .map_err(harness_to_remote_error)?
        } else {
            return Err(RemoteError::invalid_request(
                "harness.subagents.read requires `taskId` or `sessionId`",
            ));
        };

        Ok(json!({
            "type": "harness.subagents.read",
            "subagents": subagents,
        }))
    }
}

impl RemoteCommandHandler for HarnessRemoteCommandHandler {
    fn handle(&self, device_id: &str, request: Value) -> Result<Value, RemoteError> {
        let cmd_type = required_non_empty_str(&request, "type")?;
        match cmd_type.as_str() {
            "tasks.list" => self.handle_tasks_list(&request),
            "tasks.get" => self.handle_tasks_get(&request),
            "provider.status.read" => self.handle_provider_status(),
            "connection.resume" => Ok(self.handle_connection_resume(device_id, &request)),
            "timeline.snapshot" => self.handle_timeline_snapshot(&request),
            "timeline.subscribe" => self.handle_timeline_subscribe(&request),
            "interaction.pending.read" => self.handle_interaction_pending(&request),
            "interaction.respond" => self.handle_interaction_respond(&request),
            "chat.send" => self.handle_chat_send(&request),
            "chat.interrupt" => self.handle_chat_interrupt(&request),
            "harness.status" => self.handle_harness_status(),
            "harness.mode.switch" => self.handle_harness_mode_switch(&request),
            "harness.trajectory.read" => self.handle_harness_trajectory_read(&request),
            "harness.subagents.read" => self.handle_harness_subagents_read(&request),
            other => Err(RemoteError::invalid_request(format!(
                "unsupported remote command `{other}`"
            ))),
        }
    }
}

/// Sync-friendly local HTTP bridge host wrapping `lilia-plugin-remote`'s [`RemoteBridgeHandle`].
pub struct RemoteBridgeServer {
    rt: Option<tokio::runtime::Runtime>,
    handle: Option<RemoteBridgeHandle>,
    local_addr: SocketAddr,
    bridge_url: String,
}

impl RemoteBridgeServer {
    /// Starts the local HTTP/1.1 JSON remote bridge on `addr` using `manager` and `handler`.
    pub fn start(
        addr: SocketAddr,
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
    ) -> Result<Self, HarnessError> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;

        let handle = if tokio::runtime::Handle::try_current().is_ok() {
            let rt_handle = rt.handle().clone();
            std::thread::spawn(move || rt_handle.block_on(start_bridge(addr, manager, handler)))
                .join()
                .map_err(|_| {
                    HarnessError::Runtime("remote bridge startup thread panicked".into())
                })?
        } else {
            rt.block_on(start_bridge(addr, manager, handler))
        }?;

        let local_addr = handle.local_addr();
        let bridge_url = handle.bridge_url();
        Ok(Self {
            rt: Some(rt),
            handle: Some(handle),
            local_addr,
            bridge_url,
        })
    }

    /// Starts the local HTTP/1.1 JSON remote bridge bound to `127.0.0.1:0`.
    pub fn start_loopback(
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
    ) -> Result<Self, HarnessError> {
        Self::start(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            manager,
            handler,
        )
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn bridge_url(&self) -> String {
        self.bridge_url.clone()
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        let Some(rt) = self.rt.take() else {
            drop(handle);
            return;
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            let _ = std::thread::spawn(move || {
                rt.block_on(handle.shutdown());
            })
            .join();
        } else {
            rt.block_on(handle.shutdown());
        }
    }
}

impl Drop for RemoteBridgeServer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

struct RemoteTimelineEvent {
    id: String,
    sequence: u64,
    json: Value,
}

fn project_remote_timeline_events(events: &[AgentEventEnvelope]) -> Vec<RemoteTimelineEvent> {
    let mut out = Vec::new();
    for env in events {
        let id = if env.meta.event_id.trim().is_empty() {
            format!("seq-{}", env.sequence)
        } else {
            env.meta.event_id.clone()
        };
        let projected = match &env.event {
            AgentEvent::ContextInjected {
                turn_id,
                text,
                provenance,
            } => Some((
                "context",
                "Context",
                text.clone(),
                "info",
                Some(turn_id.as_str()),
                json!({
                    "providerId": provenance.provider_id,
                    "sourceKind": provenance.source_kind,
                    "sourceId": provenance.source_id,
                    "summary": text,
                }),
            )),
            AgentEvent::UserMessage {
                turn_id, content, ..
            } => Some((
                "message",
                "User",
                content.clone(),
                "success",
                Some(turn_id.as_str()),
                json!({
                    "role": "user",
                    "content": content,
                }),
            )),
            AgentEvent::ToolCall {
                turn_id,
                call_id,
                name,
                input,
            }
            | AgentEvent::ToolCallStarted {
                turn_id,
                call_id,
                name,
                input,
            } => Some((
                "tool_call",
                "Tool Call",
                name.clone(),
                "running",
                Some(turn_id.as_str()),
                json!({
                    "toolName": name,
                    "callId": call_id,
                    "input": input,
                }),
            )),
            AgentEvent::ToolCallCompleted {
                turn_id,
                call_id,
                summary,
                ..
            }
            | AgentEvent::ToolResult {
                turn_id,
                call_id,
                summary,
                ..
            } => Some((
                "tool_result",
                "Tool Result",
                summary.clone(),
                "success",
                Some(turn_id.as_str()),
                json!({
                    "callId": call_id,
                    "output": summary,
                }),
            )),
            AgentEvent::ApprovalRequest { request } => Some((
                "tool_consent",
                "Approval Request",
                request.summary.clone(),
                "waiting",
                Some(request.turn_id.as_str()),
                json!({
                    "toolName": request.tool,
                    "actionId": request.action_id,
                    "description": request.summary,
                }),
            )),
            AgentEvent::SubAgentStatus { turn_id, status } => Some((
                "subagent",
                "Subagent",
                status.summary.clone(),
                "info",
                Some(turn_id.as_str()),
                json!({
                    "childRunId": status.child_run_id,
                    "summary": status.summary,
                }),
            )),
            AgentEvent::FinalResponse {
                turn_id, summary, ..
            } => Some((
                "message",
                "Assistant",
                summary.clone(),
                "success",
                Some(turn_id.as_str()),
                json!({
                    "role": "assistant",
                    "content": summary,
                }),
            )),
            AgentEvent::Failed { turn_id, error } => Some((
                "error",
                "Error",
                format!("{}: {}", error.code, error.message),
                "failed",
                turn_id.as_deref(),
                json!({
                    "code": error.code,
                    "error": error.message,
                }),
            )),
            AgentEvent::Cancelled { turn_id } => Some((
                "cancelled",
                "Cancelled",
                format!("turn `{turn_id}` cancelled"),
                "cancelled",
                Some(turn_id.as_str()),
                json!({
                    "reason": "cancelled",
                }),
            )),
            _ => None,
        };

        if let Some((kind, title, summary, status, turn_id, payload)) = projected {
            out.push(RemoteTimelineEvent {
                id: id.clone(),
                sequence: env.sequence,
                json: json!({
                    "id": id,
                    "sequence": env.sequence,
                    "kind": kind,
                    "title": title,
                    "summary": summary,
                    "status": status,
                    "turnId": turn_id.or(env.meta.turn_id.as_deref()),
                    "payload": payload,
                }),
            });
        }
    }
    out
}

fn serialize_task_summary(task: &ProductTask, project_names: &BTreeMap<String, String>) -> Value {
    let project_name = task
        .project_id
        .as_ref()
        .and_then(|pid| project_names.get(pid.as_str()))
        .cloned();
    json!({
        "taskId": task.id.as_str(),
        "id": task.id.as_str(),
        "projectId": task.project_id.as_ref().map(|p| p.as_str()),
        "projectName": project_name,
        "title": task.title,
        "status": task_status_str(task.status),
        "dependsOn": task.depends_on.iter().map(|d| d.as_str()).collect::<Vec<_>>(),
        "createdAt": task.created_at,
        "updatedAt": task.updated_at,
        "pinned": task.pinned,
    })
}

fn task_status_str(status: ProductTaskStatus) -> &'static str {
    match status {
        ProductTaskStatus::Draft => "draft",
        ProductTaskStatus::Waiting => "waiting",
        ProductTaskStatus::Running => "running",
        ProductTaskStatus::Blocked => "blocked",
        ProductTaskStatus::Done => "done",
        ProductTaskStatus::Cancelled => "cancelled",
    }
}

fn run_status_str(status: &AgentRunStatus) -> &'static str {
    match status {
        AgentRunStatus::Completed => "completed",
        AgentRunStatus::WaitingApproval => "waiting_approval",
        AgentRunStatus::WaitingInteraction => "waiting_interaction",
        AgentRunStatus::Cancelled => "cancelled",
        AgentRunStatus::Failed => "failed",
        AgentRunStatus::BudgetExceeded => "budget_exceeded",
    }
}

fn parse_task_id(obj: &Value, field: &str) -> Result<TaskId, RemoteError> {
    let raw = required_non_empty_str(obj, field)?;
    TaskId::new(raw).map_err(product_to_remote_error)
}

fn required_non_empty_str(obj: &Value, field: &str) -> Result<String, RemoteError> {
    optional_non_empty_str(obj, field)
        .ok_or_else(|| RemoteError::invalid_request(format!("missing required `{field}`")))
}

fn optional_non_empty_str(obj: &Value, field: &str) -> Option<String> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn parse_interaction_approval(payload: &Value) -> Result<bool, RemoteError> {
    if let Some(approve) = payload.get("approve").and_then(Value::as_bool) {
        return Ok(approve);
    }
    let result = payload.get("result").unwrap_or(payload);
    if let Some(action) = result.get("action").and_then(Value::as_str) {
        return match action.trim().to_ascii_lowercase().as_str() {
            "approve" | "accept" | "allow" => Ok(true),
            "decline" | "reject" | "deny" => Ok(false),
            other => Err(RemoteError::invalid_request(format!(
                "unsupported interaction action `{other}`"
            ))),
        };
    }
    if let Some(decision) = result.get("decision").and_then(Value::as_str) {
        return match decision.trim().to_ascii_lowercase().as_str() {
            "allow" | "accept" | "approve" | "approved" => Ok(true),
            "deny" | "decline" | "reject" | "rejected" => Ok(false),
            other => Err(RemoteError::invalid_request(format!(
                "unsupported interaction decision `{other}`"
            ))),
        };
    }
    if let Some(cancelled) = result.get("cancelled").and_then(Value::as_bool) {
        return Ok(!cancelled);
    }
    Err(RemoteError::invalid_request(
        "interaction.respond requires `result.action`, `result.decision`, or `approve`",
    ))
}

fn product_to_remote_error(err: ProductError) -> RemoteError {
    match err {
        ProductError::NotFound { entity, id } => {
            RemoteError::not_found(format!("{entity} `{id}` not found"))
        }
        ProductError::InvalidInput { field, message } => {
            RemoteError::invalid_request(format!("{field}: {message}"))
        }
        ProductError::PermissionDenied { message } => RemoteError::unauthorized(message),
        ProductError::Unavailable { message } => RemoteError::unavailable(message),
        other => RemoteError::internal(other.to_string()),
    }
}

fn harness_to_remote_error(err: HarnessError) -> RemoteError {
    match err {
        HarnessError::Storage(product) => product_to_remote_error(product),
        HarnessError::Remote(remote) => remote,
        HarnessError::Agent(msg)
            if msg.contains("provider_unavailable") || msg.contains("unavailable") =>
        {
            RemoteError::unavailable(msg)
        }
        HarnessError::Agent(msg) if msg.contains("not found") => RemoteError::not_found(msg),
        other => RemoteError::internal(other.to_string()),
    }
}
