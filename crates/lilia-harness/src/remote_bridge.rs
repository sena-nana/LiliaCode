use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use lilia_contracts::{ProductError, ProductTask, ProductTaskStatus, ProjectId, TaskId};
use lilia_platform::power::KeepAwakeGuard;
use lilia_plugin_coding::{
    DEFAULT_MAX_DIFF_BYTES, git_diff_bounded, git_diff_staged, git_diff_unstaged,
};
use lilia_plugin_remote::{
    KeepAwakeBackend, RemoteBridgeEvent, RemoteBridgeHandle, RemoteCommandHandler,
    RemoteControlManager, RemoteError, start_bridge,
};
use lilia_plugin_workspace::WorkspaceSandbox;
use lilia_storage::{LiliaDataPaths, SqliteProductStore};
use mutsuki_agent_contracts::{
    AgentEvent, AgentEventEnvelope, AgentPermissionMode, AgentRunStatus, InteractionKind,
    InteractionResolution, ModelStreamEvent, PermissionDecision, PermissionDecisionKind,
};
use mutsuki_runtime_host::PluginScopeManager;
use serde_json::{Value, json};

use crate::HarnessError;
use crate::ask_user::{parse_ask_user_form, pending_interactions_from_events};
use crate::engine::LiliaAgentEngine;
use crate::mode::LiliaMode;
use crate::plan_mode::{SUBMIT_PLAN_TOOL_NAME, parse_plan_submission};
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
    remote_manager: Mutex<Option<Arc<RemoteControlManager>>>,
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
            remote_manager: Mutex::new(None),
        }
    }

    /// Attaches a [`RemoteControlManager`] so executed remote commands broadcast live SSE events.
    pub fn attach_remote_manager(&self, manager: Arc<RemoteControlManager>) {
        if let Ok(mut slot) = self.remote_manager.lock() {
            *slot = Some(manager);
        }
    }

    fn attached_manager(&self) -> Option<Arc<RemoteControlManager>> {
        self.remote_manager
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    fn emit_event(
        &self,
        event_type: &str,
        task_id: Option<&str>,
        session_id: Option<&str>,
        payload: Value,
    ) {
        if let Some(manager) = self.attached_manager() {
            manager.publish_event(
                event_type,
                task_id.map(str::to_owned),
                session_id.map(str::to_owned),
                payload,
            );
        }
    }

    fn spawn_session_sse_relay(
        &self,
        task_id: &TaskId,
        session_id: &str,
    ) -> Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)> {
        let manager = self.attached_manager()?;
        let stream = self.engine.subscribe_session_stream(session_id).ok()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let task_id_str = task_id.as_str().to_owned();
        let session_id_str = session_id.to_owned();

        let join = std::thread::Builder::new()
            .name("lilia-remote-sse-relay".to_string())
            .spawn(move || {
                let relay_batch = |envelopes: Vec<AgentEventEnvelope>| {
                    for projected in project_remote_timeline_events(&envelopes) {
                        manager.publish_event(
                            "turn.event",
                            Some(task_id_str.clone()),
                            Some(session_id_str.clone()),
                            projected.json,
                        );
                    }
                };
                let relay_live = |live: mutsuki_agent_bundle::LiveModelStreamEvent| match live.event
                {
                    ModelStreamEvent::MessageDelta { text, .. } if !text.is_empty() => {
                        manager.publish_event(
                            "turn.delta",
                            Some(task_id_str.clone()),
                            Some(session_id_str.clone()),
                            json!({
                                "kind": "text",
                                "delta": text,
                            }),
                        );
                    }
                    ModelStreamEvent::ReasoningDelta { text, .. } if !text.is_empty() => {
                        manager.publish_event(
                            "turn.delta",
                            Some(task_id_str.clone()),
                            Some(session_id_str.clone()),
                            json!({
                                "kind": "reasoning",
                                "delta": text,
                            }),
                        );
                    }
                    _ => {}
                };
                while !stop_flag.load(Ordering::Acquire) {
                    if let Some(live) = stream.live.recv_timeout(Duration::from_millis(20)) {
                        relay_live(live);
                        while let Some(more) = stream.live.try_recv() {
                            relay_live(more);
                        }
                    }
                    match stream.durable.next_timeout(Duration::ZERO) {
                        Ok(Some(envelopes)) if !envelopes.is_empty() => relay_batch(envelopes),
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                while let Some(more) = stream.live.try_recv() {
                    relay_live(more);
                }
                while let Ok(Some(envelopes)) = stream.durable.next_timeout(Duration::ZERO) {
                    if envelopes.is_empty() {
                        break;
                    }
                    relay_batch(envelopes);
                }
            })
            .ok()?;

        Some((stop, join))
    }

    fn emit_run_outcome_events(&self, task_id: &TaskId, session_id: &str, status: &AgentRunStatus) {
        let status_label = run_status_str(status);
        match status {
            AgentRunStatus::WaitingApproval => {
                let interactions = self
                    .bound_session_events(task_id)
                    .ok()
                    .flatten()
                    .map(|(_, events)| {
                        pending_approvals_from_events(&events)
                            .into_iter()
                            .map(|req| {
                                json!({
                                    "taskId": task_id.as_str(),
                                    "requestId": req.action_id,
                                    "toolName": req.tool,
                                    "summary": req.summary,
                                    "turnId": req.turn_id,
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                self.emit_event(
                    "approval.requested",
                    Some(task_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": task_id.as_str(),
                        "sessionId": session_id,
                        "interactions": interactions,
                    }),
                );
            }
            AgentRunStatus::WaitingInteraction => {
                let interactions = self
                    .bound_session_events(task_id)
                    .ok()
                    .flatten()
                    .map(|(_, events)| {
                        pending_interactions_from_events(&events)
                            .into_iter()
                            .map(|req| project_pending_interaction_json(task_id, &req))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                self.emit_event(
                    "interaction.requested",
                    Some(task_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": task_id.as_str(),
                        "sessionId": session_id,
                        "interactions": interactions,
                    }),
                );
            }
            AgentRunStatus::Completed => {
                self.emit_event(
                    "turn.completed",
                    Some(task_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": task_id.as_str(),
                        "sessionId": session_id,
                        "status": status_label,
                    }),
                );
            }
            AgentRunStatus::Cancelled => {
                self.emit_event(
                    "turn.cancelled",
                    Some(task_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": task_id.as_str(),
                        "sessionId": session_id,
                        "status": status_label,
                    }),
                );
            }
            AgentRunStatus::Failed | AgentRunStatus::BudgetExceeded => {
                self.emit_event(
                    "turn.failed",
                    Some(task_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": task_id.as_str(),
                        "sessionId": session_id,
                        "status": status_label,
                    }),
                );
            }
        }
        self.emit_event(
            "task.updated",
            Some(task_id.as_str()),
            Some(session_id),
            json!({
                "taskId": task_id.as_str(),
                "sessionId": session_id,
                "status": status_label,
            }),
        );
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
                let mut list: Vec<Value> = pending_approvals_from_events(&events)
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
                    .collect();
                for req in pending_interactions_from_events(&events) {
                    list.push(project_pending_interaction_json(&task_id, &req));
                }
                list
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

        let (session_id_for_relay, events) = self
            .bound_session_events(&task_id)?
            .ok_or_else(|| RemoteError::not_found(format!("task `{task_id}` has no session")))?;
        let pending = pending_approvals_from_events(&events);
        if let Some(approval_req) = pending.into_iter().find(|req| {
            req.action_id == request_id
                || format!("{}:{}:{}", req.turn_id, req.action_id, req.version) == request_id
        }) {
            let approve = parse_interaction_approval(payload)?;
            let decision = PermissionDecision {
                session_id: approval_req.session_id.clone(),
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
            let relay = self.spawn_session_sse_relay(&task_id, &approval_req.session_id);
            let result = self
                .task_bridge(&mode)
                .submit_task_approval(&task_id, &approval_req.turn_id, vec![decision])
                .map_err(harness_to_remote_error);
            if let Some((stop, join)) = relay {
                stop.store(true, Ordering::Release);
                let _ = join.join();
            }
            let result = result?;

            let status_label = run_status_str(&result.status);
            self.emit_event(
                "approval.resolved",
                Some(task_id.as_str()),
                Some(&approval_req.session_id),
                json!({
                    "taskId": task_id.as_str(),
                    "requestId": request_id,
                    "approved": approve,
                    "status": status_label,
                }),
            );
            self.emit_run_outcome_events(&task_id, &approval_req.session_id, &result.status);

            return Ok(json!({
                "type": "interaction.respond",
                "accepted": true,
                "taskId": task_id.as_str(),
                "requestId": request_id,
                "status": status_label,
            }));
        }

        let interaction_req = pending_interactions_from_events(&events)
            .into_iter()
            .find(|req| {
                req.interaction_id == request_id
                    || format!("{}:{}:{}", req.turn_id, req.interaction_id, req.version)
                        == request_id
            })
            .ok_or_else(|| {
                RemoteError::not_found(format!(
                    "pending interaction `{request_id}` not found for task `{task_id}`"
                ))
            })?;

        let resolution = build_remote_interaction_resolution(&interaction_req, payload)?;
        let accepted = resolution.accepted;
        let mode = self.current_mode()?;
        let relay = self.spawn_session_sse_relay(&task_id, &session_id_for_relay);
        let result = self
            .task_bridge(&mode)
            .submit_task_interaction(&task_id, &interaction_req.turn_id, vec![resolution])
            .map_err(harness_to_remote_error);
        if let Some((stop, join)) = relay {
            stop.store(true, Ordering::Release);
            let _ = join.join();
        }
        let result = result?;

        let status_label = run_status_str(&result.status);
        self.emit_event(
            "interaction.resolved",
            Some(task_id.as_str()),
            Some(&session_id_for_relay),
            json!({
                "taskId": task_id.as_str(),
                "requestId": request_id,
                "accepted": accepted,
                "status": status_label,
            }),
        );
        self.emit_run_outcome_events(&task_id, &session_id_for_relay, &result.status);

        Ok(json!({
            "type": "interaction.respond",
            "accepted": accepted,
            "taskId": task_id.as_str(),
            "requestId": request_id,
            "status": status_label,
        }))
    }

    fn execute_task_turn<F>(
        &self,
        task_id: &TaskId,
        session_id: &str,
        run_fn: F,
    ) -> Result<crate::AgentRunResult, RemoteError>
    where
        F: FnOnce() -> Result<crate::AgentRunResult, crate::HarnessError>,
    {
        self.emit_event(
            "turn.started",
            Some(task_id.as_str()),
            Some(session_id),
            json!({
                "taskId": task_id.as_str(),
                "sessionId": session_id,
                "status": "running",
            }),
        );
        self.emit_event(
            "task.updated",
            Some(task_id.as_str()),
            Some(session_id),
            json!({
                "taskId": task_id.as_str(),
                "sessionId": session_id,
                "status": "running",
            }),
        );

        let relay = self.spawn_session_sse_relay(task_id, session_id);
        let result = run_fn().map_err(harness_to_remote_error);
        if let Some((stop, join)) = relay {
            stop.store(true, Ordering::Release);
            let _ = join.join();
        }
        let result = result?;
        self.emit_run_outcome_events(task_id, session_id, &result.status);
        Ok(result)
    }

    fn handle_chat_send(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let content = required_non_empty_str(request, "content")?;
        let mode = self.current_mode()?;
        let bridge = self.task_bridge(&mode);
        let session = bridge
            .ensure_task_session(&task_id)
            .map_err(harness_to_remote_error)?;
        let result = self.execute_task_turn(&task_id, &session.session_id, || {
            bridge.run_task_prompt(&task_id, &content)
        })?;

        Ok(json!({
            "type": "chat.send",
            "accepted": true,
            "taskId": task_id.as_str(),
            "sessionId": session.session_id,
            "status": run_status_str(&result.status),
        }))
    }

    fn handle_chat_retry(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let mode = self.current_mode()?;
        let bridge = self.task_bridge(&mode);
        let prepared = bridge
            .prepare_regenerate_session(&task_id, None)
            .map_err(harness_to_remote_error)?;
        let result = self.execute_task_turn(&task_id, &prepared.session_id, || {
            bridge.run_prepared_turn(&prepared)
        })?;

        Ok(json!({
            "type": "chat.retry",
            "accepted": true,
            "taskId": task_id.as_str(),
            "sessionId": prepared.session_id,
            "status": run_status_str(&result.status),
        }))
    }

    fn handle_agent_session_open(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let mode = self.current_mode()?;
        let session = self
            .task_bridge(&mode)
            .ensure_task_session(&task_id)
            .map_err(harness_to_remote_error)?;
        Ok(json!({
            "type": "agent.session.open",
            "session": {
                "session_id": session.session_id,
                "cell": {
                    "generation": session.turn_count,
                },
            },
            "context": {},
        }))
    }

    fn handle_agent_wire(&self, request: &Value) -> Result<Value, RemoteError> {
        let envelope = request
            .get("envelope")
            .ok_or_else(|| RemoteError::invalid_request("agent.wire requires `envelope`"))?;
        let req_id = envelope
            .get("request_id")
            .cloned()
            .unwrap_or_else(|| json!(1));
        let wire_req = envelope.get("request").ok_or_else(|| {
            RemoteError::invalid_request("agent.wire envelope requires `request`")
        })?;
        let method = required_non_empty_str(wire_req, "method")?;
        match method.as_str() {
            "negotiate" => Ok(json!({
                "type": "agent.wire",
                "envelope": {
                    "request_id": req_id,
                    "response": {
                        "Ok": {
                            "type": "negotiated",
                            "value": { "version": 1 }
                        }
                    }
                }
            })),
            "submit_turn" => {
                let params = wire_req.get("params").ok_or_else(|| {
                    RemoteError::invalid_request("agent.wire `submit_turn` requires `params`")
                })?;
                let session_id = required_non_empty_str(params, "session_id")?;
                let content = params
                    .get("messages")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|msg| msg.get("content"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        RemoteError::invalid_request(
                            "agent.wire `submit_turn` requires non-empty messages[0].content",
                        )
                    })?
                    .to_owned();
                let task_id = self
                    .product_store
                    .find_task_id_by_session(&session_id)
                    .map_err(product_to_remote_error)?
                    .ok_or_else(|| {
                        RemoteError::not_found(format!("no task bound to session `{session_id}`"))
                    })?;
                let mode = self.current_mode()?;
                let bridge = self.task_bridge(&mode);
                self.execute_task_turn(&task_id, &session_id, || {
                    bridge.run_task_prompt(&task_id, &content)
                })?;
                Ok(json!({
                    "type": "agent.wire",
                    "envelope": {
                        "request_id": req_id,
                        "response": {
                            "Ok": {
                                "type": "accepted",
                                "value": { "session_id": session_id }
                            }
                        }
                    }
                }))
            }
            other => Err(RemoteError::invalid_request(format!(
                "unsupported agent.wire method `{other}`"
            ))),
        }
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
        let session_id = bindings
            .first()
            .map(|binding| binding.agent_session.as_str().to_owned());
        let interrupted = if let Some(binding) = bindings.first() {
            self.engine
                .interrupt_session(binding.agent_session.as_str())
                .map_err(harness_to_remote_error)?
        } else {
            false
        };
        self.emit_event(
            "turn.cancelled",
            Some(task_id.as_str()),
            session_id.as_deref(),
            json!({
                "taskId": task_id.as_str(),
                "interrupted": interrupted,
            }),
        );
        self.emit_event(
            "task.updated",
            Some(task_id.as_str()),
            session_id.as_deref(),
            json!({
                "taskId": task_id.as_str(),
                "status": if interrupted { "cancelled" } else { "idle" },
            }),
        );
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
        let mcp_tools: Vec<String> = lilia_plugin_mcp::tool_descriptors(&self.engine.mcp_manager())
            .into_iter()
            .map(|d| d.name)
            .collect();
        let user_tools = self.engine.loaded_user_plugin_tool_names();
        let compiled = spec
            .compile_agent_profile_with_dynamic_tools(false, &mcp_tools, &user_tools)
            .map_err(|err| RemoteError::internal(err.message))?;
        let compiled_plan = spec
            .compile_plan_agent_profile()
            .map_err(|err| RemoteError::internal(err.message))?;
        self.engine
            .configure_profile(&compiled)
            .map_err(harness_to_remote_error)?;
        self.engine
            .configure_profile(&compiled_plan)
            .map_err(harness_to_remote_error)?;

        {
            let mut guard = self
                .shared_mode
                .lock()
                .map_err(|_| RemoteError::internal("shared harness mode lock poisoned"))?;
            guard.active_mode = mode;
            guard.profile_id = compiled.profile_id.clone();
            guard.default_permission_mode = mode.capabilities().default_permission_mode;
        }

        self.emit_event(
            "mode.changed",
            None,
            None,
            json!({
                "activeMode": mode.as_str(),
                "profileId": compiled.profile_id,
                "capabilities": mode.capabilities(),
            }),
        );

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

    fn handle_project_create_task(&self, request: &Value) -> Result<Value, RemoteError> {
        let project_id = match optional_non_empty_str(request, "projectId") {
            Some(raw) => Some(ProjectId::new(raw).map_err(product_to_remote_error)?),
            None => None,
        };
        let title = required_non_empty_str(request, "title")?;
        let mode = self.current_mode()?;
        let task = self
            .task_bridge(&mode)
            .create_task(project_id.as_ref(), &title)
            .map_err(harness_to_remote_error)?;
        let project_names = self.project_names()?;
        let summary = serialize_task_summary(&task, &project_names);
        self.emit_event(
            "task.created",
            Some(task.id.as_str()),
            None,
            json!({ "task": summary }),
        );
        Ok(json!({
            "type": "project.create_task",
            "task": serialize_task_summary(&task, &project_names),
        }))
    }

    fn handle_project_delete_task(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let mode = self.current_mode()?;
        self.task_bridge(&mode)
            .delete_task(&task_id)
            .map_err(harness_to_remote_error)?;
        self.emit_event(
            "task.deleted",
            Some(task_id.as_str()),
            None,
            json!({ "taskId": task_id.as_str() }),
        );
        Ok(json!({
            "type": "project.delete_task",
            "taskId": task_id.as_str(),
            "deleted": true,
        }))
    }

    fn validate_requested_model(&self, model_id: &str) -> Result<(), RemoteError> {
        let profiles = load_provider_profiles(&self.paths).map_err(harness_to_remote_error)?;
        let mut allowed = BTreeSet::new();
        for profile in &profiles {
            let primary = profile.model.trim();
            if !primary.is_empty() {
                allowed.insert(primary.to_owned());
            }
            for model in &profile.models {
                let trimmed = model.trim();
                if !trimmed.is_empty() {
                    allowed.insert(trimmed.to_owned());
                }
            }
        }
        if let Some(default_model) = self.engine.active_default_model() {
            let trimmed = default_model.trim();
            if !trimmed.is_empty() {
                allowed.insert(trimmed.to_owned());
            }
        }
        if allowed.is_empty() {
            return Err(RemoteError::invalid_request(format!(
                "cannot switch to model `{model_id}`: no configured provider models are available"
            )));
        }
        if !allowed.contains(model_id) {
            return Err(RemoteError::invalid_request(format!(
                "model `{model_id}` is not configured on any provider"
            )));
        }
        Ok(())
    }

    fn handle_task_switch_model(&self, request: &Value) -> Result<Value, RemoteError> {
        let task_id = parse_task_id(request, "taskId")?;
        let model = optional_non_empty_str(request, "model");
        if let Some(ref model_id) = model {
            self.validate_requested_model(model_id)?;
        }
        let mode = self.current_mode()?;
        let bridge = self.task_bridge(&mode);
        bridge
            .set_task_model_override(&task_id, model.as_deref())
            .map_err(harness_to_remote_error)?;
        let effective_model = model
            .clone()
            .or_else(|| self.engine.effective_model_for_profile(&mode.profile_id));
        self.emit_event(
            "task.updated",
            Some(task_id.as_str()),
            None,
            json!({
                "taskId": task_id.as_str(),
                "modelOverride": model,
                "effectiveModel": effective_model,
            }),
        );
        Ok(json!({
            "type": "task.switch_model",
            "taskId": task_id.as_str(),
            "modelOverride": model,
            "effectiveModel": effective_model,
        }))
    }

    fn handle_coding_get_diff(&self, request: &Value) -> Result<Value, RemoteError> {
        let project_id = if let Some(raw_project) = optional_non_empty_str(request, "projectId") {
            ProjectId::new(raw_project).map_err(product_to_remote_error)?
        } else if let Some(raw_task) = optional_non_empty_str(request, "taskId") {
            let task_id = TaskId::new(raw_task).map_err(product_to_remote_error)?;
            let task = self
                .product_store
                .get_task(&task_id)
                .map_err(product_to_remote_error)?;
            task.project_id.ok_or_else(|| {
                RemoteError::invalid_request("task is not bound to a project workspace")
            })?
        } else {
            return Err(RemoteError::invalid_request(
                "coding.get_diff requires `projectId` or `taskId`",
            ));
        };

        let project = self
            .product_store
            .get_project(&project_id)
            .map_err(product_to_remote_error)?;
        let workspace_path = project.workspace_path.ok_or_else(|| {
            RemoteError::invalid_request("project has no configured workspacePath")
        })?;
        let sandbox = WorkspaceSandbox::new(&workspace_path)
            .map_err(|err| RemoteError::invalid_request(err.to_string()))?;
        let max_bytes = request
            .get("maxBytes")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_MAX_DIFF_BYTES)
            .clamp(1, DEFAULT_MAX_DIFF_BYTES);
        let scope = optional_non_empty_str(request, "scope")
            .unwrap_or_else(|| "all".to_string())
            .to_ascii_lowercase();
        let diff = match scope.as_str() {
            "all" => git_diff_bounded(&sandbox, max_bytes),
            "staged" => git_diff_staged(&sandbox, max_bytes),
            "unstaged" => git_diff_unstaged(&sandbox, max_bytes),
            other => {
                return Err(RemoteError::invalid_request(format!(
                    "unsupported diff scope `{other}`"
                )));
            }
        }
        .map_err(|err| RemoteError::internal(err.to_string()))?;

        Ok(json!({
            "type": "coding.get_diff",
            "projectId": project_id.as_str(),
            "scope": scope,
            "isGitRepo": diff.is_git_repo,
            "files": diff.files,
            "rawDiff": diff.raw_diff,
            "truncated": diff.truncated,
        }))
    }
}

impl RemoteCommandHandler for HarnessRemoteCommandHandler {
    fn handle(&self, device_id: &str, request: Value) -> Result<Value, RemoteError> {
        let cmd_type = required_non_empty_str(&request, "type")?;
        match cmd_type.as_str() {
            "tasks.list" => self.handle_tasks_list(&request),
            "tasks.get" => self.handle_tasks_get(&request),
            "project.create_task" => self.handle_project_create_task(&request),
            "project.delete_task" => self.handle_project_delete_task(&request),
            "task.switch_model" => self.handle_task_switch_model(&request),
            "coding.get_diff" => self.handle_coding_get_diff(&request),
            "provider.status.read" => self.handle_provider_status(),
            "connection.resume" => Ok(self.handle_connection_resume(device_id, &request)),
            "timeline.snapshot" => self.handle_timeline_snapshot(&request),
            "timeline.subscribe" => self.handle_timeline_subscribe(&request),
            "interaction.pending.read" => self.handle_interaction_pending(&request),
            "interaction.respond" => self.handle_interaction_respond(&request),
            "chat.send" => self.handle_chat_send(&request),
            "chat.retry" => self.handle_chat_retry(&request),
            "chat.interrupt" => self.handle_chat_interrupt(&request),
            "agent.session.open" => self.handle_agent_session_open(&request),
            "agent.wire" => self.handle_agent_wire(&request),
            "harness.status" => self.handle_harness_status(),
            "harness.mode.switch" => self.handle_harness_mode_switch(&request),
            "harness.trajectory.read" => self.handle_harness_trajectory_read(&request),
            "harness.subagents.read" => self.handle_harness_subagents_read(&request),
            other => Err(RemoteError::invalid_request(format!(
                "unsupported remote command `{other}`"
            ))),
        }
    }

    fn on_bridge_attached(&self, manager: &Arc<RemoteControlManager>) {
        self.attach_remote_manager(Arc::clone(manager));
    }
}

#[derive(Debug, Default)]
struct PlatformKeepAwakeBackend {
    guard: Mutex<Option<KeepAwakeGuard>>,
}

impl KeepAwakeBackend for PlatformKeepAwakeBackend {
    fn set_awake(&self, active: bool) -> Result<(), RemoteError> {
        let mut slot = self
            .guard
            .lock()
            .map_err(|_| RemoteError::internal("keep-awake guard lock poisoned"))?;
        if active {
            if slot.is_none() {
                let acquired = KeepAwakeGuard::acquire()
                    .map_err(|err| RemoteError::internal(err.to_string()))?;
                *slot = Some(acquired);
            }
        } else {
            *slot = None;
        }
        Ok(())
    }
}

pub const SERVICE_LOCK_REL_DIR: &str = "run";
pub const SERVICE_LOCK_FILE_NAME: &str = "service.lock";
pub const SERVICE_JSON_FILE_NAME: &str = "service.json";

/// Active external `lilia-service --serve` daemon detected via OS lock + `service.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedServiceInfo {
    pub pid: u32,
    pub bind_addr: String,
    pub bridge_url: String,
}

/// Probes `$LILIA_HOME/run/service.lock` and `$LILIA_HOME/run/service.json` to detect whether an
/// external `lilia-service --serve` daemon is actively running for `lilia_home`.
pub fn detect_running_lilia_service(lilia_home: &std::path::Path) -> Option<AttachedServiceInfo> {
    let run_dir = lilia_home.join(SERVICE_LOCK_REL_DIR);
    let os_lock_path = run_dir.join(SERVICE_LOCK_FILE_NAME);
    let json_path = run_dir.join(SERVICE_JSON_FILE_NAME);
    if !os_lock_path.exists() || !json_path.exists() {
        return None;
    }
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&os_lock_path)
        .ok()?;
    match lock_file.try_lock() {
        Ok(()) => {
            drop(lock_file);
            None
        }
        Err(_) => {
            let raw = std::fs::read_to_string(&json_path).ok()?;
            let parsed: Value = serde_json::from_str(&raw).ok()?;
            let bind_addr = parsed
                .get("bind_addr")
                .and_then(Value::as_str)?
                .trim()
                .to_owned();
            if bind_addr.is_empty() {
                return None;
            }
            let pid = parsed
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let bridge_url = if let Ok(sock) = bind_addr.parse::<SocketAddr>()
                && sock.ip().is_unspecified()
            {
                let ip = lilia_plugin_remote::detect_lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
                format!("http://{ip}:{}", sock.port())
            } else {
                format!("http://{bind_addr}")
            };
            Some(AttachedServiceInfo {
                pid,
                bind_addr,
                bridge_url,
            })
        }
    }
}

/// Sync-friendly local HTTP + SSE bridge host wrapping `lilia-plugin-remote`'s
/// [`RemoteBridgeHandle`] and `lilia_platform::power::KeepAwakeGuard`.
pub struct RemoteBridgeServer {
    rt: Option<tokio::runtime::Runtime>,
    handle: Arc<Mutex<Option<RemoteBridgeHandle>>>,
    watcher_stop_tx: Option<tokio::sync::watch::Sender<bool>>,
    watcher_task: Option<tokio::task::JoinHandle<()>>,
    manager: Arc<RemoteControlManager>,
    keep_awake_backend: Arc<PlatformKeepAwakeBackend>,
    local_addr: Arc<RwLock<SocketAddr>>,
    bridge_url: Arc<RwLock<String>>,
}

impl RemoteBridgeServer {
    /// Starts the local HTTP/1.1 JSON + SSE remote bridge on `addr` using `manager` and `handler`.
    ///
    /// Automatically wires `lilia_platform::power::KeepAwakeGuard` into `manager` when
    /// `host_enabled && keep_awake_enabled` and releases it on disable or drop.
    pub fn start(
        addr: SocketAddr,
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
    ) -> Result<Self, HarnessError> {
        Self::start_with_advertised_host(addr, None, manager, handler, false)
    }

    fn start_with_advertised_host(
        addr: SocketAddr,
        advertised_host: Option<IpAddr>,
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
        watch_configured_port: bool,
    ) -> Result<Self, HarnessError> {
        let keep_awake_backend = Arc::new(PlatformKeepAwakeBackend::default());
        manager.set_keep_awake_backend(Some(keep_awake_backend.clone()))?;

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .inspect_err(|_| {
                let _ = manager.set_keep_awake_backend(None);
            })?;

        let bridge_manager = Arc::clone(&manager);
        let start_handler = Arc::clone(&handler);
        let handle = if tokio::runtime::Handle::try_current().is_ok() {
            let rt_handle = rt.handle().clone();
            std::thread::spawn(move || {
                rt_handle.block_on(start_bridge(addr, bridge_manager, start_handler))
            })
            .join()
            .map_err(|_| {
                let _ = manager.set_keep_awake_backend(None);
                HarnessError::Runtime("remote bridge startup thread panicked".into())
            })?
        } else {
            rt.block_on(start_bridge(addr, bridge_manager, start_handler))
        }
        .inspect_err(|_| {
            let _ = manager.set_keep_awake_backend(None);
        })?;

        let initial_addr = handle.local_addr();
        let initial_url = match advertised_host {
            Some(host) => format!("http://{}:{port}", host, port = initial_addr.port()),
            None => handle.bridge_url(),
        };
        let handle_slot = Arc::new(Mutex::new(Some(handle)));
        let local_addr = Arc::new(RwLock::new(initial_addr));
        let bridge_url = Arc::new(RwLock::new(initial_url));

        let (watcher_stop_tx, watcher_task) = if watch_configured_port {
            let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
            let mut port_rx = manager.subscribe_configured_port();
            let _ = port_rx.borrow_and_update();
            let mgr = Arc::clone(&manager);
            let cmd_handler = Arc::clone(&handler);
            let slot_ref = Arc::clone(&handle_slot);
            let addr_ref = Arc::clone(&local_addr);
            let url_ref = Arc::clone(&bridge_url);
            let bind_ip = addr.ip();
            let task = rt.spawn(async move {
                loop {
                    tokio::select! {
                        changed = stop_rx.changed() => {
                            if changed.is_err() || *stop_rx.borrow() {
                                break;
                            }
                        }
                        changed = port_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            let new_port = *port_rx.borrow_and_update();
                            let current_port = addr_ref.read().map(|a| a.port()).unwrap_or(0);
                            if new_port == 0 || new_port == current_port {
                                continue;
                            }
                            let old = slot_ref.lock().ok().and_then(|mut g| g.take());
                            if let Some(old_handle) = old {
                                old_handle.shutdown().await;
                            }
                            let preferred = SocketAddr::new(bind_ip, new_port);
                            let restarted = match start_bridge(
                                preferred,
                                Arc::clone(&mgr),
                                Arc::clone(&cmd_handler),
                            )
                            .await
                            {
                                Ok(h) => Ok(h),
                                Err(_) => {
                                    let fallback = SocketAddr::new(bind_ip, 0);
                                    start_bridge(
                                        fallback,
                                        Arc::clone(&mgr),
                                        Arc::clone(&cmd_handler),
                                    )
                                    .await
                                }
                            };
                            if let Ok(new_handle) = restarted {
                                let new_local = new_handle.local_addr();
                                let new_url = match advertised_host {
                                    Some(host) => format!("http://{}:{port}", host, port = new_local.port()),
                                    None => new_handle.bridge_url(),
                                };
                                if let Ok(mut w) = addr_ref.write() {
                                    *w = new_local;
                                }
                                if let Ok(mut w) = url_ref.write() {
                                    *w = new_url.clone();
                                }
                                if let Ok(mut g) = slot_ref.lock() {
                                    *g = Some(new_handle);
                                }
                                mgr.publish_event(
                                    "host.status",
                                    None,
                                    None,
                                    json!({
                                        "configuredPort": new_port,
                                        "boundPort": new_local.port(),
                                        "bridgeUrl": new_url,
                                    }),
                                );
                            }
                        }
                    }
                }
            });
            (Some(stop_tx), Some(task))
        } else {
            (None, None)
        };

        Ok(Self {
            rt: Some(rt),
            handle: handle_slot,
            watcher_stop_tx,
            watcher_task,
            manager,
            keep_awake_backend,
            local_addr,
            bridge_url,
        })
    }

    /// Starts the local HTTP/1.1 JSON + SSE remote bridge bound to `127.0.0.1:0`.
    pub fn start_loopback(
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
    ) -> Result<Self, HarnessError> {
        Self::start_with_advertised_host(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            None,
            manager,
            handler,
            false,
        )
    }

    /// Starts the loopback HTTP/1.1 JSON + SSE remote bridge bound to
    /// `127.0.0.1:<configured_port>` (falling back to `:0` only on bind conflict) and
    /// automatically restarts the listener if `configured_port` changes while running.
    pub fn start_loopback_configured_port(
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
    ) -> Result<Self, HarnessError> {
        let preferred_port = manager.configured_port();
        let preferred_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), preferred_port);
        match Self::start_with_advertised_host(
            preferred_addr,
            None,
            Arc::clone(&manager),
            Arc::clone(&handler),
            true,
        ) {
            Ok(server) => Ok(server),
            Err(_) if preferred_port != 0 => {
                let fallback_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
                Self::start_with_advertised_host(
                    fallback_addr,
                    None,
                    manager,
                    handler,
                    true,
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Starts the LAN-accessible HTTP/1.1 JSON + SSE remote bridge bound to
    /// `0.0.0.0:<configured_port>` (default `41478`, falling back to a free ephemeral port only on
    /// bind conflict), advertising the detected non-loopback LAN IPv4 address.
    pub fn start_lan(
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
    ) -> Result<Self, HarnessError> {
        let lan_ip = detect_lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
        let preferred_port = manager.configured_port();
        let preferred_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), preferred_port);
        match Self::start_with_advertised_host(
            preferred_addr,
            Some(IpAddr::V4(lan_ip)),
            Arc::clone(&manager),
            Arc::clone(&handler),
            true,
        ) {
            Ok(server) => Ok(server),
            Err(_) if preferred_port != 0 => {
                let fallback_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
                Self::start_with_advertised_host(
                    fallback_addr,
                    Some(IpAddr::V4(lan_ip)),
                    manager,
                    handler,
                    true,
                )
            }
            Err(err) => Err(err),
        }
    }

    pub fn local_addr(&self) -> SocketAddr {
        *self
            .local_addr
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn bridge_url(&self) -> String {
        self.bridge_url
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Returns the attached [`RemoteControlManager`] for event publishing and status queries.
    pub fn manager(&self) -> &Arc<RemoteControlManager> {
        &self.manager
    }

    /// Broadcasts a live SSE event (`task.updated`, `approval.requested`, `mode.changed`,
    /// `turn.completed`, etc.) to all authenticated `GET /events` clients.
    pub fn publish_event(
        &self,
        event_type: impl Into<String>,
        task_id: Option<String>,
        session_id: Option<String>,
        payload: Value,
    ) -> RemoteBridgeEvent {
        self.manager
            .publish_event(event_type, task_id, session_id, payload)
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        let _ = self.manager.set_keep_awake_backend(None);
        let _ = self.keep_awake_backend.set_awake(false);
        if let Some(stop_tx) = self.watcher_stop_tx.take() {
            let _ = stop_tx.send(true);
        }
        let watcher_task = self.watcher_task.take();
        let Some(rt) = self.rt.take() else {
            if let Ok(mut g) = self.handle.lock() {
                let _ = g.take();
            }
            return;
        };
        let handle_slot = Arc::clone(&self.handle);
        let do_shutdown = async move {
            if let Some(wt) = watcher_task {
                let _ = wt.await;
            }
            let existing = handle_slot.lock().ok().and_then(|mut g| g.take());
            if let Some(handle) = existing {
                handle.shutdown().await;
            }
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            let _ = std::thread::spawn(move || {
                rt.block_on(do_shutdown);
            })
            .join();
        } else {
            rt.block_on(do_shutdown);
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
                ..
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

fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

fn project_pending_interaction_json(
    task_id: &TaskId,
    req: &mutsuki_agent_contracts::InteractionRequest,
) -> Value {
    let kind = if req.kind == InteractionKind::PlanConfirm
        || req.source_tool.as_deref() == Some(SUBMIT_PLAN_TOOL_NAME)
    {
        "plan_confirm"
    } else {
        "ask_user"
    };
    let form = parse_ask_user_form(req);
    let plan = parse_plan_submission(req);
    let title = plan
        .as_ref()
        .map(|p| p.title.as_str())
        .unwrap_or_else(|| req.prompt.as_str());
    json!({
        "taskId": task_id.as_str(),
        "requestId": req.interaction_id,
        "interactionId": req.interaction_id,
        "turnId": req.turn_id,
        "version": req.version,
        "kind": kind,
        "backend": "mutsuki-harness",
        "payload": {
            "title": title,
            "prompt": req.prompt,
            "sourceTool": req.source_tool,
            "form": form,
            "plan": plan,
        },
    })
}

fn build_remote_interaction_resolution(
    req: &mutsuki_agent_contracts::InteractionRequest,
    payload: &Value,
) -> Result<InteractionResolution, RemoteError> {
    let result = payload.get("result").unwrap_or(payload);
    if result
        .get("cancelled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || result
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(|a| {
                matches!(
                    a.trim().to_ascii_lowercase().as_str(),
                    "cancel" | "cancelled"
                )
            })
        || payload.get("accepted").and_then(Value::as_bool) == Some(false)
    {
        return Ok(InteractionResolution {
            session_id: req.session_id.clone(),
            turn_id: req.turn_id.clone(),
            version: req.version,
            interaction_id: req.interaction_id.clone(),
            accepted: false,
            response: json!({ "cancelled": true }),
        });
    }

    let response = if let Some(resp) = result.get("response").or_else(|| payload.get("response")) {
        if resp.is_object() {
            resp.clone()
        } else {
            json!({ "value": resp })
        }
    } else if let Some(answers) = result.get("answers") {
        json!({ "answers": answers })
    } else if req.kind == InteractionKind::PlanConfirm
        || req.source_tool.as_deref() == Some(SUBMIT_PLAN_TOOL_NAME)
    {
        let approve = parse_interaction_approval(payload)?;
        let feedback = result
            .get("feedback")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if approve {
            json!({ "decision": "approve", "approved": true })
        } else {
            json!({ "decision": "revise", "approved": false, "feedback": feedback })
        }
    } else {
        result.clone()
    };

    Ok(InteractionResolution {
        session_id: req.session_id.clone(),
        turn_id: req.turn_id.clone(),
        version: req.version,
        interaction_id: req.interaction_id.clone(),
        accepted: true,
        response,
    })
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

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use lilia_platform::power::active_keep_awake_count;
    use lilia_plugin_remote::{
        AndroidEndpoint, PROTOCOL_VERSION, PairDeviceInput, RemoteDispatchEnvelope,
        sign_remote_request,
    };
    use serde_json::{Value, json};
    use tempfile::tempdir;

    use crate::{LiliaHarnessRuntime, LiliaMode};

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }

    fn read_sse_frame(reader: &mut BufReader<TcpStream>) -> std::io::Result<String> {
        let mut frame = String::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            if line == "\n" || line == "\r\n" {
                if !frame.is_empty() {
                    break;
                }
                continue;
            }
            frame.push_str(&line);
        }
        Ok(frame)
    }

    #[test]
    fn remote_bridge_server_wires_platform_keep_awake_guard_and_releases_on_disable_and_drop() {
        let home = tempdir().expect("tempdir");
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");

        let baseline = active_keep_awake_count();
        runtime.remote_set_host_enabled(true).expect("host on");
        runtime
            .remote_set_keep_awake_enabled(true)
            .expect("keep awake on");

        let bridge = runtime
            .start_local_remote_bridge()
            .expect("start remote bridge");
        assert!(
            runtime.remote_manager().is_keep_awake_active(),
            "keep-awake must be active when host_enabled && keep_awake_enabled"
        );
        assert!(active_keep_awake_count() > baseline);

        // Disabling keep_awake releases the guard immediately.
        runtime
            .remote_set_keep_awake_enabled(false)
            .expect("keep awake off");
        assert!(!runtime.remote_manager().is_keep_awake_active());
        assert_eq!(active_keep_awake_count(), baseline);

        // Re-enabling engages it again; disabling host releases it.
        runtime
            .remote_set_keep_awake_enabled(true)
            .expect("keep awake back on");
        assert!(runtime.remote_manager().is_keep_awake_active());
        assert!(active_keep_awake_count() > baseline);

        runtime.remote_set_host_enabled(false).expect("host off");
        assert!(!runtime.remote_manager().is_keep_awake_active());
        assert_eq!(active_keep_awake_count(), baseline);

        // Re-enable host, then drop RemoteBridgeServer -> guard releases automatically.
        runtime.remote_set_host_enabled(true).expect("host back on");
        assert!(runtime.remote_manager().is_keep_awake_active());
        assert!(active_keep_awake_count() > baseline);

        drop(bridge);
        assert!(!runtime.remote_manager().is_keep_awake_active());
        assert_eq!(active_keep_awake_count(), baseline);
    }

    #[test]
    fn remote_bridge_enforces_token_auth_revocation_and_streams_harness_sse_events() {
        let home = tempdir().expect("tempdir");
        let runtime =
            LiliaHarnessRuntime::open_in_dir(home.path(), LiliaMode::Standard).expect("open");
        let project = runtime.create_project("SseProj", None).expect("project");
        let task = runtime
            .create_task(Some(&project.id), "SSE Live Task")
            .expect("task");

        runtime.remote_set_host_enabled(true).expect("host on");
        let bridge = runtime
            .start_local_remote_bridge()
            .expect("start loopback bridge");
        let base_url = bridge.bridge_url();
        let client = reqwest::blocking::Client::new();

        // Pair via POST /pair to obtain high-entropy device token.
        let ticket = runtime
            .remote_start_pairing(&base_url)
            .expect("start pairing");
        let pair_resp = client
            .post(format!("{base_url}/pair"))
            .json(&PairDeviceInput {
                ticket_id: ticket.ticket_id,
                challenge: ticket.challenge,
                device_name: "Pixel SSE".into(),
                protocol_version: PROTOCOL_VERSION,
                android_endpoint: AndroidEndpoint {
                    endpoint_id: "android-sse-1".into(),
                    relay_url: None,
                    direct_addresses: Vec::new(),
                },
            })
            .send()
            .expect("POST /pair");
        assert_eq!(pair_resp.status().as_u16(), 200);
        let pair_json: Value = pair_resp.json().expect("pair json");
        let token = pair_json["authToken"]
            .as_str()
            .expect("authToken")
            .to_string();

        let make_envelope = |id: &str, request: Value| {
            serde_json::to_vec(&RemoteDispatchEnvelope {
                id: id.to_owned(),
                protocol_version: PROTOCOL_VERSION,
                sent_at: now_ms(),
                device_id: "android-sse-1".into(),
                request,
            })
            .unwrap()
        };

        // 1. Unauthenticated /dispatch fails 401.
        let unauth = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .body(make_envelope("u-1", json!({ "type": "tasks.list" })))
            .send()
            .expect("unauth dispatch");
        assert_eq!(unauth.status().as_u16(), 401);

        // 2. Wrong token fails 401.
        let wrong = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", "Bearer bogus-token")
            .body(make_envelope("u-2", json!({ "type": "tasks.list" })))
            .send()
            .expect("wrong token dispatch");
        assert_eq!(wrong.status().as_u16(), 401);

        // 3. Connect authenticated GET /events SSE stream.
        let mut sse_tcp = TcpStream::connect(bridge.local_addr()).expect("connect sse");
        sse_tcp
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        let sse_req = format!(
            "GET /events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: text/event-stream\r\n\r\n",
            bridge.local_addr(),
            token
        );
        sse_tcp.write_all(sse_req.as_bytes()).expect("write sse");
        let mut sse_reader = BufReader::new(sse_tcp);
        let mut status_line = String::new();
        sse_reader.read_line(&mut status_line).expect("status line");
        assert!(status_line.starts_with("HTTP/1.1 200 OK"));
        loop {
            let mut hdr = String::new();
            sse_reader.read_line(&mut hdr).expect("hdr");
            if hdr == "\r\n" || hdr == "\n" || hdr.is_empty() {
                break;
            }
        }
        let connected = read_sse_frame(&mut sse_reader).expect("connected frame");
        assert!(connected.contains("event: connected"));

        // 4. Send signed harness.mode.switch and chat.interrupt via /dispatch -> live SSE frames arrive!
        let mode_body = make_envelope(
            "m-1",
            json!({ "type": "harness.mode.switch", "mode": "code" }),
        );
        let ts1 = now_ms();
        let sig1 = sign_remote_request(&token, ts1, &mode_body);
        let mode_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("X-Lilia-Timestamp", ts1.to_string())
            .header("X-Lilia-Signature", sig1)
            .body(mode_body)
            .send()
            .expect("mode switch dispatch");
        assert_eq!(mode_resp.status().as_u16(), 200);

        let mode_frame = read_sse_frame(&mut sse_reader).expect("mode.changed sse frame");
        assert!(mode_frame.contains("event: mode.changed"));
        assert!(mode_frame.contains("\"activeMode\":\"code\""));

        let intr_body = make_envelope(
            "i-1",
            json!({ "type": "chat.interrupt", "taskId": task.id.as_str() }),
        );
        let ts2 = now_ms() + 1;
        let sig2 = sign_remote_request(&token, ts2, &intr_body);
        let intr_resp = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("X-Lilia-Timestamp", ts2.to_string())
            .header("X-Lilia-Signature", sig2)
            .body(intr_body)
            .send()
            .expect("interrupt dispatch");
        assert_eq!(intr_resp.status().as_u16(), 200);

        let cancel_frame = read_sse_frame(&mut sse_reader).expect("turn.cancelled sse frame");
        assert!(cancel_frame.contains("event: turn.cancelled"));
        assert!(cancel_frame.contains(task.id.as_str()));

        let task_frame = read_sse_frame(&mut sse_reader).expect("task.updated sse frame");
        assert!(task_frame.contains("event: task.updated"));
        assert!(task_frame.contains(task.id.as_str()));

        // 5. Revoke device -> /dispatch returns 403 Forbidden.
        runtime
            .remote_revoke_device("android-sse-1")
            .expect("revoke device");
        let revoked = client
            .post(format!("{base_url}/dispatch"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .body(make_envelope("r-1", json!({ "type": "tasks.list" })))
            .send()
            .expect("revoked dispatch");
        assert_eq!(revoked.status().as_u16(), 403);

        bridge.shutdown();
    }

    #[test]
    fn start_lan_uses_configured_port_and_falls_back_only_on_conflict() {
        let dir = tempdir().expect("tempdir");
        let runtime = LiliaHarnessRuntime::open(
            lilia_storage::LiliaDataPaths::from_home(dir.path()),
            LiliaMode::Standard,
        )
        .expect("open runtime");
        let conflict = std::net::TcpListener::bind("0.0.0.0:0").expect("bind ephemeral port");
        let busy_port = conflict.local_addr().expect("busy local addr").port();

        let status = runtime
            .remote_manager()
            .set_configured_port(busy_port)
            .expect("persist configured port");
        assert_eq!(status.configured_port, busy_port);

        // With busy_port occupied, start_lan falls back to an ephemeral free port.
        let fallback_bridge =
            super::RemoteBridgeServer::start_lan(runtime.remote_manager(), runtime.remote_handler())
                .expect("start_lan fallback on bind conflict");
        assert_ne!(fallback_bridge.local_addr().port(), busy_port);
        fallback_bridge.shutdown();

        // Once the conflict clears, start_lan binds the persisted configured_port directly.
        drop(conflict);
        let fixed_bridge =
            super::RemoteBridgeServer::start_lan(runtime.remote_manager(), runtime.remote_handler())
                .expect("start_lan configured port");
        assert_eq!(fixed_bridge.local_addr().port(), busy_port);
        fixed_bridge.shutdown();
    }

    #[test]
    fn remote_commands_create_delete_switch_model_and_get_diff_work() {
        use lilia_plugin_remote::RemoteCommandHandler;
        use std::process::Command;

        let dir = tempdir().expect("tempdir");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).expect("create repo dir");

        let init = Command::new("git")
            .args(["init"])
            .current_dir(&repo_dir)
            .output()
            .expect("git init");
        assert!(init.status.success(), "git init failed");
        let _ = Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(&repo_dir)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.name", "Test User"])
            .current_dir(&repo_dir)
            .output();
        std::fs::write(repo_dir.join("hello.txt"), "one\n").expect("write initial file");
        let _ = Command::new("git")
            .args(["add", "hello.txt"])
            .current_dir(&repo_dir)
            .output();
        let commit = Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(&repo_dir)
            .output()
            .expect("git commit");
        assert!(commit.status.success(), "git commit failed");
        std::fs::write(repo_dir.join("hello.txt"), "one\ntwo\n").expect("modify file");

        let runtime = LiliaHarnessRuntime::open(
            lilia_storage::LiliaDataPaths::from_home(dir.path()),
            LiliaMode::Code,
        )
        .expect("open runtime");
        runtime
            .save_provider_profile(crate::LiliaProviderProfile {
                id: "anthropic-test".into(),
                label: "Anthropic Test".into(),
                protocol_family: "anthropic.messages".into(),
                endpoint: "https://api.anthropic.com".into(),
                model: "claude-sonnet-4-6".into(),
                credential_key: String::new(),
                is_default: true,
                models: vec!["claude-sonnet-4-6".into(), "claude-3-5-haiku-20241022".into()],
                ..Default::default()
            })
            .expect("save provider profile");
        let project = runtime
            .create_project("Repo Project", Some(&repo_dir.to_string_lossy()))
            .expect("create project");
        let handler = runtime.remote_handler();

        let created = handler
            .handle(
                "dev-1",
                json!({
                    "type": "project.create_task",
                    "projectId": project.id.as_str(),
                    "title": "Remote Created Task",
                }),
            )
            .expect("project.create_task");
        let created_id = created["task"]["taskId"]
            .as_str()
            .expect("created taskId")
            .to_string();
        assert_eq!(created["task"]["title"], "Remote Created Task");

        let unknown_err = handler
            .handle(
                "dev-1",
                json!({
                    "type": "task.switch_model",
                    "taskId": created_id,
                    "model": "nonexistent-model-xyz",
                }),
            )
            .expect_err("unconfigured model must be rejected");
        assert_eq!(unknown_err.code, "invalidRequest");

        let switched = handler
            .handle(
                "dev-1",
                json!({
                    "type": "task.switch_model",
                    "taskId": created_id,
                    "model": "claude-sonnet-4-6",
                }),
            )
            .expect("task.switch_model");
        assert_eq!(switched["modelOverride"], "claude-sonnet-4-6");
        assert_eq!(switched["effectiveModel"], "claude-sonnet-4-6");

        let cleared = handler
            .handle(
                "dev-1",
                json!({
                    "type": "task.switch_model",
                    "taskId": created_id,
                    "model": Value::Null,
                }),
            )
            .expect("clearing model override must succeed");
        assert_eq!(cleared["modelOverride"], Value::Null);

        let diff = handler
            .handle(
                "dev-1",
                json!({
                    "type": "coding.get_diff",
                    "taskId": created_id,
                }),
            )
            .expect("coding.get_diff");
        assert_eq!(diff["isGitRepo"], true);
        let raw_diff = diff["rawDiff"].as_str().expect("rawDiff str");
        assert!(raw_diff.contains("+two"));

        let deleted = handler
            .handle(
                "dev-1",
                json!({
                    "type": "project.delete_task",
                    "taskId": created_id,
                }),
            )
            .expect("project.delete_task");
        assert_eq!(deleted["deleted"], true);
        assert!(
            runtime
                .list_tasks()
                .expect("list_tasks")
                .into_iter()
                .all(|t| t.id.as_str() != created_id)
        );
    }

    #[test]
    fn live_bridge_restarts_when_configured_port_changes() {
        let dir = tempdir().expect("tempdir");
        let runtime = LiliaHarnessRuntime::open(
            lilia_storage::LiliaDataPaths::from_home(dir.path()),
            LiliaMode::Standard,
        )
        .expect("open runtime");

        let probe1 = std::net::TcpListener::bind("127.0.0.1:0").expect("probe1");
        let port1 = probe1.local_addr().unwrap().port();
        drop(probe1);
        let probe2 = std::net::TcpListener::bind("127.0.0.1:0").expect("probe2");
        let port2 = probe2.local_addr().unwrap().port();
        drop(probe2);
        assert_ne!(port1, port2);

        runtime
            .remote_set_configured_port(port1)
            .expect("set initial port");
        let bridge = super::RemoteBridgeServer::start_loopback_configured_port(
            runtime.remote_manager(),
            runtime.remote_handler(),
        )
        .expect("start bridge");
        assert_eq!(bridge.local_addr().port(), port1);

        runtime
            .remote_set_configured_port(port2)
            .expect("update configured port while running");

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline && bridge.local_addr().port() != port2 {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(bridge.local_addr().port(), port2);

        let client = reqwest::blocking::Client::new();
        let resp = client
            .get(format!("http://127.0.0.1:{port2}/status"))
            .send()
            .expect("GET /status on restarted port");
        assert_eq!(resp.status().as_u16(), 200);
        assert!(
            TcpStream::connect(format!("127.0.0.1:{port1}")).is_err(),
            "old port must be closed after live restart"
        );
        bridge.shutdown();
    }
}
