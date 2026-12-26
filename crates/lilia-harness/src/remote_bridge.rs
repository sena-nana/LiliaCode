use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use lilia_contracts::{ConversationId, ProductConversation, ProductError, ProjectId};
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
    AgentEvent, AgentEventEnvelope, AgentRunStatus, AgentSession, InteractionRequest,
    ModelStreamEvent, PermissionDecisionKind,
};
use mutsuki_runtime_host::PluginScopeManager;
use serde_json::{Value, json};

use crate::HarnessError;
use crate::ask_user::{AskUserAnswer, pending_interactions_from_events};
use crate::conversation_bridge::{LiliaConversationBridge, is_criteria_only_note, new_turn_id};
use crate::conversation_workspace::{has_worktree, prepare_workspace};
use crate::engine::LiliaAgentEngine;
use crate::mode::LiliaMode;
use crate::permission_mode::LiliaPermissionMode;
use crate::profile_store::load_profile_spec;
use crate::provider_config::load_provider_profiles;
use crate::remote_interaction::{
    PhoneAnswer, interaction_request_id, pending_interaction_json, read_answer,
};
use crate::sent_message::SentMessage;
use crate::timeline_projection::{approval_line, approval_lines};
use crate::trajectory::without_choices_never_applied;
use crate::waiting_approval::{ApprovalAnswer, PendingApproval};

const MAX_APPROVAL_DESCRIPTION_CHARS: usize = 4_000;

#[derive(Clone, Debug)]
pub(crate) struct SharedHarnessMode {
    pub active_mode: LiliaMode,
    pub profile_id: String,
    pub default_permission_mode: LiliaPermissionMode,
}

type FirstAnswers = BTreeMap<ConversationId, (String, Vec<AskUserAnswer>)>;

/// Real PC-authoritative [`RemoteCommandHandler`] wired to `ProductRepository`,
/// [`LiliaAgentEngine`], `SqliteSessionPersistence`, provider config, and mode profiles.
pub struct HarnessRemoteCommandHandler {
    paths: LiliaDataPaths,
    product_store: Arc<SqliteProductStore>,
    engine: Arc<LiliaAgentEngine>,
    scope_manager: PluginScopeManager,
    shared_mode: Arc<Mutex<SharedHarnessMode>>,
    remote_manager: Mutex<Option<Arc<RemoteControlManager>>>,
    /// The first answers to a request with several questions, with the id of that request.
    first_answers: Mutex<FirstAnswers>,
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
            first_answers: Mutex::default(),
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
        conversation_id: Option<&str>,
        session_id: Option<&str>,
        payload: Value,
    ) {
        if let Some(manager) = self.attached_manager() {
            manager.publish_event(
                event_type,
                conversation_id.map(str::to_owned),
                session_id.map(str::to_owned),
                payload,
            );
        }
    }

    fn spawn_session_sse_relay(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
    ) -> Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)> {
        let manager = self.attached_manager()?;
        let stream = self.engine.subscribe_session_stream(session_id).ok()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let conversation_id_str = conversation_id.as_str().to_owned();
        let session_id_str = session_id.to_owned();
        let engine = Arc::clone(&self.engine);

        let join = std::thread::Builder::new()
            .name("lilia-remote-sse-relay".to_string())
            .spawn(move || {
                let relay_batch = |envelopes: Vec<AgentEventEnvelope>| {
                    let asks = |envelope: &AgentEventEnvelope| {
                        matches!(envelope.event, AgentEvent::ApprovalRequest { .. })
                    };
                    let approvals = if envelopes.iter().any(asks) {
                        let session = engine.get_session(&session_id_str);
                        session.map_or_else(
                            |_| BTreeMap::new(),
                            |session| approval_lines(&engine, &session),
                        )
                    } else {
                        BTreeMap::new()
                    };
                    for projected in project_remote_timeline_events(&envelopes, &approvals) {
                        manager.publish_event(
                            "turn.event",
                            Some(conversation_id_str.clone()),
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
                            Some(conversation_id_str.clone()),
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
                            Some(conversation_id_str.clone()),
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

    fn emit_run_outcome_events(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
        status: &AgentRunStatus,
    ) {
        let status_label = run_status_str(status);
        match status {
            AgentRunStatus::WaitingApproval => {
                let interactions = self
                    .pending_approvals(conversation_id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|pending| {
                        let (summary, _) = approval_description(&pending);
                        let request_id = approval_request_id(&pending);
                        let req = pending.request;
                        json!({
                            "taskId": conversation_id.as_str(),
                            "requestId": request_id,
                            "toolName": req.tool,
                            "summary": summary,
                            "turnId": req.turn_id,
                        })
                    })
                    .collect::<Vec<_>>();
                self.emit_event(
                    "approval.requested",
                    Some(conversation_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": conversation_id.as_str(),
                        "sessionId": session_id,
                        "interactions": interactions,
                    }),
                );
            }
            AgentRunStatus::WaitingInteraction => {
                let interactions = self.pending_questions(conversation_id).unwrap_or_default();
                self.emit_event(
                    "interaction.requested",
                    Some(conversation_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": conversation_id.as_str(),
                        "sessionId": session_id,
                        "interactions": interactions,
                    }),
                );
            }
            AgentRunStatus::Completed => {
                self.emit_event(
                    "turn.completed",
                    Some(conversation_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": conversation_id.as_str(),
                        "sessionId": session_id,
                        "status": status_label,
                    }),
                );
            }
            AgentRunStatus::Cancelled => {
                self.emit_event(
                    "turn.cancelled",
                    Some(conversation_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": conversation_id.as_str(),
                        "sessionId": session_id,
                        "status": status_label,
                    }),
                );
            }
            AgentRunStatus::Failed | AgentRunStatus::BudgetExceeded => {
                self.emit_event(
                    "turn.failed",
                    Some(conversation_id.as_str()),
                    Some(session_id),
                    json!({
                        "taskId": conversation_id.as_str(),
                        "sessionId": session_id,
                        "status": status_label,
                    }),
                );
            }
        }
        self.emit_event(
            "task.updated",
            Some(conversation_id.as_str()),
            Some(session_id),
            json!({
                "taskId": conversation_id.as_str(),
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

    fn conversation_bridge<'a>(
        &'a self,
        mode: &'a SharedHarnessMode,
    ) -> LiliaConversationBridge<'a> {
        LiliaConversationBridge::new(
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
        conversation_id: &ConversationId,
    ) -> Result<Option<(String, Vec<AgentEventEnvelope>)>, RemoteError> {
        let session = self.bound_session(conversation_id)?;
        Ok(session.map(|session| (session.session_id, session.events)))
    }

    fn timeline_events(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<RemoteTimelineEvent>, RemoteError> {
        let Some(session) = self.bound_session(conversation_id)? else {
            return Ok(Vec::new());
        };
        let approvals = approval_lines(&self.engine, &session);
        let events = without_choices_never_applied(&session.events);
        Ok(project_remote_timeline_events(&events, &approvals))
    }

    fn bound_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Option<AgentSession>, RemoteError> {
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)
            .map_err(product_to_remote_error)?;
        let Some(binding) = bindings.first() else {
            return Ok(None);
        };
        self.engine
            .get_session(binding.agent_session.as_str())
            .map(Some)
            .map_err(harness_to_remote_error)
    }

    fn pending_approvals(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<PendingApproval>, RemoteError> {
        let mode = self.current_mode()?;
        self.conversation_bridge(&mode)
            .conversation_pending_approvals(conversation_id)
            .map_err(harness_to_remote_error)
    }

    fn conversation_status(&self, conversation: &ProductConversation) -> &'static str {
        self.engine.run_states().reported_status(conversation)
    }

    fn serialize_conversation_summary(
        &self,
        conversation: &ProductConversation,
        project_names: &BTreeMap<String, String>,
    ) -> Value {
        let project_name = project_names.get(conversation.project_id.as_str()).cloned();
        json!({
            "taskId": conversation.id.as_str(),
            "id": conversation.id.as_str(),
            "projectId": conversation.project_id.as_str(),
            "projectName": project_name,
            "title": conversation.title,
            "status": self.conversation_status(conversation),
            "dependsOn": [],
            "createdAt": conversation.created_at,
            "updatedAt": conversation.updated_at,
            "pinned": conversation.pinned,
        })
    }

    fn handle_tasks_list(&self, request: &Value) -> Result<Value, RemoteError> {
        let limit = request
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(80, |value| usize::try_from(value).unwrap_or(80))
            .clamp(1, 500);
        let project_names = self.project_names()?;
        let conversations = self
            .product_store
            .list_conversations()
            .map_err(product_to_remote_error)?;
        let encoded_conversations: Vec<Value> = conversations
            .iter()
            .filter(|conversation| {
                let is_waiting = || {
                    self.engine.run_states().state(&conversation.id)
                        == crate::ConversationRunState::WaitingUser
                };
                !conversation.archived && (conversation.workflow_run_id.is_none() || is_waiting())
            })
            .take(limit)
            .map(|conversation| self.serialize_conversation_summary(conversation, &project_names))
            .collect();
        Ok(json!({
            "type": "tasks.list",
            "tasks": encoded_conversations,
        }))
    }

    fn handle_tasks_get(&self, request: &Value) -> Result<Value, RemoteError> {
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let conversation = self
            .product_store
            .get_conversation(&conversation_id)
            .map_err(product_to_remote_error)?;
        let project_names = self.project_names()?;
        let bound = self.bound_session_events(&conversation_id)?;
        let (phase, process_session_id) = match bound {
            Some((session_id, _)) => {
                let phase = if !self.pending_approvals(&conversation_id)?.is_empty() {
                    "waiting_approval"
                } else {
                    self.conversation_status(&conversation)
                };
                (phase, Some(session_id))
            }
            None => (self.conversation_status(&conversation), None),
        };
        Ok(json!({
            "type": "tasks.get",
            "task": self.serialize_conversation_summary(&conversation, &project_names),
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
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let _ = self
            .product_store
            .get_conversation(&conversation_id)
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

        let events = self.timeline_events(&conversation_id)?;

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
            "taskId": conversation_id.as_str(),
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
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let _ = self
            .product_store
            .get_conversation(&conversation_id)
            .map_err(product_to_remote_error)?;
        let after_event_id = request
            .get("afterEventId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let events = self.timeline_events(&conversation_id)?;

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
            "taskId": conversation_id.as_str(),
            "events": slice.iter().map(|item| &item.json).collect::<Vec<_>>(),
            "page": {
                "beforeCursor": before_cursor,
                "afterCursor": after_cursor,
                "hasMoreBefore": has_more_before,
                "hasMoreAfter": false,
            },
        }))
    }

    fn pending_questions(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<Value>, RemoteError> {
        let events = self.bound_session_events(conversation_id)?;
        let events = events.map_or_else(Vec::new, |(_, events)| events);
        Ok(pending_interactions_from_events(&events)
            .iter()
            .map(|request| {
                let first_answers = lock(&self.first_answers);
                let answered = answered_so_far(&first_answers, conversation_id, request).len();
                pending_interaction_json(conversation_id.as_str(), request, answered)
            })
            .collect())
    }

    fn handle_interaction_pending(&self, request: &Value) -> Result<Value, RemoteError> {
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let _ = self
            .product_store
            .get_conversation(&conversation_id)
            .map_err(product_to_remote_error)?;
        let mut interactions: Vec<Value> = self
            .pending_approvals(&conversation_id)?
            .into_iter()
            .map(|pending| {
                let (description, _) = approval_description(&pending);
                let request_id = approval_request_id(&pending);
                let req = pending.request;
                json!({
                    "taskId": conversation_id.as_str(),
                    "requestId": request_id,
                    "kind": "permission_approval",
                    "backend": "mutsuki-harness",
                    "payload": {
                        "title": format!("需要审批 · {}", req.tool),
                        "description": description,
                        "toolName": req.tool,
                        "turnId": req.turn_id,
                        "actionId": req.action_id,
                        "version": req.version,
                        "sideEffect": req.side_effect,
                    },
                })
            })
            .collect();
        interactions.extend(self.pending_questions(&conversation_id)?);

        Ok(json!({
            "type": "interaction.pending",
            "taskId": conversation_id.as_str(),
            "interactions": interactions,
        }))
    }

    fn handle_interaction_respond(&self, request: &Value) -> Result<Value, RemoteError> {
        let payload = request.get("response").unwrap_or(request);
        let conversation_id = parse_conversation_id(payload, "taskId")?;
        let request_id = required_non_empty_str(payload, "requestId")?;

        let (session_id_for_relay, events) = self
            .bound_session_events(&conversation_id)?
            .ok_or_else(|| {
                RemoteError::not_found(format!("task `{conversation_id}` has no session"))
            })?;
        let answered = self
            .pending_approvals(&conversation_id)?
            .into_iter()
            .find(|pending| {
                let req = &pending.request;
                let id = remote_request_id(&req.turn_id, &req.action_id, req.version);
                request_id == id
                    || request_id
                        .strip_prefix(&id)
                        .is_some_and(|rest| rest.starts_with(':'))
            });
        if let Some(pending) = answered {
            let approve = parse_interaction_approval(payload)?;
            let changed = || {
                self.emit_run_outcome_events(
                    &conversation_id,
                    &pending.request.session_id,
                    &AgentRunStatus::WaitingApproval,
                );
                RemoteError::invalid_request("要批准的内容已变化，请刷新后重新确认。")
            };
            if approve && request_id != approval_request_id(&pending) {
                return Err(changed());
            }
            if approve && !approval_description(&pending).1 {
                return Err(RemoteError::invalid_request(
                    "内容太长，手机上没有完整显示，请在电脑上批准。在这里仍可以拒绝。",
                ));
            }
            let approval_req = pending.request.clone();
            let answer = ApprovalAnswer {
                decision: pending.decision(if approve {
                    PermissionDecisionKind::Approved
                } else {
                    PermissionDecisionKind::Rejected
                }),
                shown: Some(pending.digest()),
                reason: None,
            };
            let mode = self.current_mode()?;
            let relay = self.spawn_session_sse_relay(&conversation_id, &approval_req.session_id);
            let result = self
                .conversation_bridge(&mode)
                .answer_conversation_approvals(
                    &conversation_id,
                    &approval_req.turn_id,
                    vec![answer],
                )
                .map_err(harness_to_remote_error);
            if let Some((stop, join)) = relay {
                stop.store(true, Ordering::Release);
                let _ = join.join();
            }
            let result = result?;
            if approve
                && self
                    .pending_approvals(&conversation_id)?
                    .iter()
                    .any(|left| left.request == approval_req)
            {
                return Err(changed());
            }

            let status_label = run_status_str(&result.status);
            self.emit_event(
                "approval.resolved",
                Some(conversation_id.as_str()),
                Some(&approval_req.session_id),
                json!({
                    "taskId": conversation_id.as_str(),
                    "requestId": request_id,
                    "approved": approve,
                    "status": status_label,
                }),
            );
            self.emit_run_outcome_events(
                &conversation_id,
                &approval_req.session_id,
                &result.status,
            );

            return Ok(json!({
                "type": "interaction.respond",
                "accepted": true,
                "taskId": conversation_id.as_str(),
                "requestId": request_id,
                "status": status_label,
            }));
        }

        let interaction_req = pending_interactions_from_events(&events)
            .into_iter()
            .find(|req| {
                let id = interaction_request_id(req, 0);
                request_id
                    .strip_prefix(&id)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
            })
            .ok_or_else(|| harness_to_remote_error(HarnessError::AlreadyAnswered))?;
        let ask_again = || {
            self.emit_run_outcome_events(
                &conversation_id,
                &session_id_for_relay,
                &AgentRunStatus::WaitingInteraction,
            );
        };
        let interaction_id = interaction_request_id(&interaction_req, 0);
        let answer = {
            // Held from reading to writing, so that two answers to one question do not both count.
            let mut first_answers = lock(&self.first_answers);
            let answered = answered_so_far(&first_answers, &conversation_id, &interaction_req);
            if request_id == interaction_request_id(&interaction_req, answered.len()) {
                let answer = read_answer(&interaction_req, answered, payload)?;
                if let PhoneAnswer::Next(answers) = &answer {
                    let so_far = (interaction_id.clone(), answers.clone());
                    first_answers.insert(conversation_id.clone(), so_far);
                }
                Some(answer)
            } else {
                None
            }
        };
        let resolution = match answer {
            None => {
                ask_again();
                return Err(RemoteError::invalid_request(
                    "问题已变化，请刷新后重新回答。",
                ));
            }
            Some(PhoneAnswer::Resolved(resolution)) => resolution,
            Some(PhoneAnswer::Next(_)) => {
                ask_again();
                return Ok(json!({
                    "type": "interaction.respond",
                    "accepted": true,
                    "taskId": conversation_id.as_str(),
                    "requestId": request_id,
                    "status": run_status_str(&AgentRunStatus::WaitingInteraction),
                }));
            }
        };
        let accepted = resolution.accepted;
        let mode = self.current_mode()?;
        let relay = self.spawn_session_sse_relay(&conversation_id, &session_id_for_relay);
        let result = self
            .conversation_bridge(&mode)
            .submit_conversation_interaction(
                &conversation_id,
                &interaction_req.turn_id,
                vec![resolution],
            )
            .map_err(harness_to_remote_error);
        if let Some((stop, join)) = relay {
            stop.store(true, Ordering::Release);
            let _ = join.join();
        }
        let result = result?;
        // The resumed turn may have asked something new by now.
        lock(&self.first_answers).retain(|_, (id, _)| *id != interaction_id);

        let status_label = run_status_str(&result.status);
        self.emit_event(
            "interaction.resolved",
            Some(conversation_id.as_str()),
            Some(&session_id_for_relay),
            json!({
                "taskId": conversation_id.as_str(),
                "requestId": request_id,
                "accepted": accepted,
                "status": status_label,
            }),
        );
        self.emit_run_outcome_events(&conversation_id, &session_id_for_relay, &result.status);

        Ok(json!({
            "type": "interaction.respond",
            "accepted": accepted,
            "taskId": conversation_id.as_str(),
            "requestId": request_id,
            "status": status_label,
        }))
    }

    fn execute_conversation_turn<F>(
        &self,
        conversation_id: &ConversationId,
        session_id: &str,
        prompt: &str,
        run_fn: F,
    ) -> Result<Option<AgentRunStatus>, RemoteError>
    where
        F: FnOnce() -> Result<Option<AgentRunStatus>, HarnessError>,
    {
        self.emit_event(
            "turn.started",
            Some(conversation_id.as_str()),
            Some(session_id),
            json!({
                "taskId": conversation_id.as_str(),
                "sessionId": session_id,
                "status": "running",
            }),
        );
        self.emit_event(
            "task.updated",
            Some(conversation_id.as_str()),
            Some(session_id),
            json!({
                "taskId": conversation_id.as_str(),
                "sessionId": session_id,
                "status": "running",
            }),
        );

        let relay = self.spawn_session_sse_relay(conversation_id, session_id);
        let result = prepare_workspace(
            &self.product_store,
            self.paths.home(),
            conversation_id,
            prompt,
        )
        .and_then(|_| run_fn())
        .map_err(harness_to_remote_error);
        if let Some((stop, join)) = relay {
            stop.store(true, Ordering::Release);
            let _ = join.join();
        }
        if let Ok(Some(status)) = &result {
            self.emit_run_outcome_events(conversation_id, session_id, status);
        } else if let Ok(conversation) = self.product_store.get_conversation(conversation_id) {
            // Nothing ran, so the conversation is still in the state before.
            self.emit_event(
                "task.updated",
                Some(conversation_id.as_str()),
                Some(session_id),
                json!({
                    "taskId": conversation_id.as_str(),
                    "sessionId": session_id,
                    "status": self.engine.run_states().reported_status(&conversation),
                }),
            );
        }
        result
    }

    fn handle_chat_send(&self, request: &Value) -> Result<Value, RemoteError> {
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let content = required_non_empty_str(request, "content")?;
        let turn_id = sent_turn_id(request, "turnId")?;
        let mode = self.current_mode()?;
        let bridge = self.conversation_bridge(&mode);
        let session = bridge
            .ensure_conversation_session(&conversation_id)
            .map_err(harness_to_remote_error)?;
        let status = self.execute_conversation_turn(
            &conversation_id,
            &session.session_id,
            &content,
            || bridge.run_sent_prompt(&conversation_id, &content, turn_id),
        )?;

        Ok(json!({
            "type": "chat.send",
            "accepted": true,
            "taskId": conversation_id.as_str(),
            "sessionId": session.session_id,
            "status": status.as_ref().map(run_status_str),
        }))
    }

    fn handle_chat_retry(&self, request: &Value) -> Result<Value, RemoteError> {
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let mode = self.current_mode()?;
        let bridge = self.conversation_bridge(&mode);
        let prepared = bridge
            .prepare_regenerate_session(&conversation_id, None)
            .map_err(harness_to_remote_error)?;
        let session_id = prepared.session_id.clone();
        let status = self.execute_conversation_turn(
            &conversation_id,
            &session_id,
            &prepared.prompt.clone(),
            || Ok(Some(bridge.run_prepared_turn(prepared)?.status)),
        )?;

        Ok(json!({
            "type": "chat.retry",
            "accepted": true,
            "taskId": conversation_id.as_str(),
            "sessionId": session_id,
            "status": status.as_ref().map(run_status_str),
        }))
    }

    fn handle_agent_session_open(&self, request: &Value) -> Result<Value, RemoteError> {
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let mode = self.current_mode()?;
        let session = self
            .conversation_bridge(&mode)
            .ensure_conversation_session(&conversation_id)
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
                let turn_id = sent_turn_id(params, "turn_id")?;
                let conversation_id = self
                    .product_store
                    .find_conversation_by_session(&session_id)
                    .map_err(product_to_remote_error)?
                    .ok_or_else(|| {
                        RemoteError::not_found(format!("no task bound to session `{session_id}`"))
                    })?;
                let mode = self.current_mode()?;
                let bridge = self.conversation_bridge(&mode);
                self.execute_conversation_turn(&conversation_id, &session_id, &content, || {
                    bridge.run_sent_prompt(&conversation_id, &content, turn_id)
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
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let _ = self
            .product_store
            .get_conversation(&conversation_id)
            .map_err(product_to_remote_error)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(&conversation_id)
            .map_err(product_to_remote_error)?;
        let session_id = bindings
            .first()
            .map(|binding| binding.agent_session.as_str().to_owned());
        let mode = self.current_mode()?;
        let interrupted = self
            .conversation_bridge(&mode)
            .interrupt_conversation(&conversation_id)
            .map_err(harness_to_remote_error)?;
        self.emit_event(
            "turn.cancelled",
            Some(conversation_id.as_str()),
            session_id.as_deref(),
            json!({
                "taskId": conversation_id.as_str(),
                "interrupted": interrupted,
            }),
        );
        self.emit_event(
            "task.updated",
            Some(conversation_id.as_str()),
            session_id.as_deref(),
            json!({
                "taskId": conversation_id.as_str(),
                "status": if interrupted { "cancelled" } else { "idle" },
            }),
        );
        Ok(json!({
            "type": "chat.interrupt",
            "accepted": true,
            "taskId": conversation_id.as_str(),
            "interrupted": interrupted,
        }))
    }

    fn handle_harness_status(&self) -> Result<Value, RemoteError> {
        let projects = self
            .product_store
            .list_projects()
            .map_err(product_to_remote_error)?;
        let conversations = self
            .product_store
            .list_conversations()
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
            "taskCount": conversations.len(),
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
        let mcp_tools: Vec<String> = self
            .engine
            .mcp()
            .tool_descriptors()
            .into_iter()
            .map(|d| d.name)
            .collect();
        let user_tools = self.engine.loaded_user_plugin_tool_names();
        let compiled = spec
            .compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_tools)
            .map_err(|err| RemoteError::internal(err.message))?;
        self.engine.set_profile_spec_settings(&spec);
        self.engine
            .configure_profile(&compiled)
            .map_err(harness_to_remote_error)?;

        {
            let mut guard = self
                .shared_mode
                .lock()
                .map_err(|_| RemoteError::internal("shared harness mode lock poisoned"))?;
            guard.active_mode = mode;
            guard.profile_id = compiled.profile_id.clone();
            guard.default_permission_mode = spec.default_permission_mode.unwrap_or_else(|| {
                LiliaPermissionMode::from_agent_mode(mode.capabilities().default_permission_mode)
            });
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
        let mut view = if let Some(raw_conversation) = optional_non_empty_str(request, "taskId") {
            let conversation_id =
                ConversationId::new(raw_conversation).map_err(product_to_remote_error)?;
            let mode = self.current_mode()?;
            self.conversation_bridge(&mode)
                .conversation_trajectory(&conversation_id)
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

        // Only context shown to the model has a provenance.
        view.groups.retain(|group| group.provenance.is_none());
        view.recalled_memories_by_turn.clear();
        view.principles_by_turn.clear();

        Ok(json!({
            "type": "harness.trajectory.read",
            "trajectory": view,
        }))
    }

    fn handle_harness_subagents_read(&self, request: &Value) -> Result<Value, RemoteError> {
        let subagents = if let Some(raw_conversation) = optional_non_empty_str(request, "taskId") {
            let conversation_id =
                ConversationId::new(raw_conversation).map_err(product_to_remote_error)?;
            let mode = self.current_mode()?;
            self.conversation_bridge(&mode)
                .conversation_subagents(&conversation_id)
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
        let conversation = self
            .conversation_bridge(&mode)
            .create_conversation(project_id.as_ref(), &title)
            .map_err(harness_to_remote_error)?;
        let project_names = self.project_names()?;
        let summary = self.serialize_conversation_summary(&conversation, &project_names);
        self.emit_event(
            "task.created",
            Some(conversation.id.as_str()),
            None,
            json!({ "task": summary }),
        );
        Ok(json!({
            "type": "project.create_task",
            "task": self.serialize_conversation_summary(&conversation, &project_names),
        }))
    }

    fn handle_project_delete_task(&self, request: &Value) -> Result<Value, RemoteError> {
        let conversation_id = parse_conversation_id(request, "taskId")?;
        if has_worktree(&self.product_store, &conversation_id).map_err(harness_to_remote_error)? {
            return Err(harness_to_remote_error(HarnessError::WorktreeInUse));
        }
        let mode = self.current_mode()?;
        self.conversation_bridge(&mode)
            .delete_conversation(&conversation_id)
            .map_err(harness_to_remote_error)?;
        self.emit_event(
            "task.deleted",
            Some(conversation_id.as_str()),
            None,
            json!({ "taskId": conversation_id.as_str() }),
        );
        Ok(json!({
            "type": "project.delete_task",
            "taskId": conversation_id.as_str(),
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
        let conversation_id = parse_conversation_id(request, "taskId")?;
        let model = optional_non_empty_str(request, "model");
        if let Some(ref model_id) = model {
            self.validate_requested_model(model_id)?;
        }
        let mode = self.current_mode()?;
        let bridge = self.conversation_bridge(&mode);
        bridge
            .set_conversation_model_override(&conversation_id, model.as_deref())
            .map_err(harness_to_remote_error)?;
        let effective_model = model
            .clone()
            .or_else(|| self.engine.effective_model_for_profile(&mode.profile_id));
        self.emit_event(
            "task.updated",
            Some(conversation_id.as_str()),
            None,
            json!({
                "taskId": conversation_id.as_str(),
                "modelOverride": model,
                "effectiveModel": effective_model,
            }),
        );
        Ok(json!({
            "type": "task.switch_model",
            "taskId": conversation_id.as_str(),
            "modelOverride": model,
            "effectiveModel": effective_model,
        }))
    }

    fn handle_coding_get_diff(&self, request: &Value) -> Result<Value, RemoteError> {
        let project_id = if let Some(raw_project) = optional_non_empty_str(request, "projectId") {
            ProjectId::new(raw_project).map_err(product_to_remote_error)?
        } else if let Some(raw_conversation) = optional_non_empty_str(request, "taskId") {
            let conversation_id =
                ConversationId::new(raw_conversation).map_err(product_to_remote_error)?;
            let conversation = self
                .product_store
                .get_conversation(&conversation_id)
                .map_err(product_to_remote_error)?;
            conversation.project_id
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
        Self::start_with_port_watch(addr, manager, handler, false)
    }

    fn start_with_port_watch(
        addr: SocketAddr,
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
        let initial_url = handle.bridge_url();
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
                                let new_url = new_handle.bridge_url();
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
        Self::start_with_port_watch(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            manager,
            handler,
            false,
        )
    }

    /// Starts the loopback HTTP/1.1 JSON + SSE remote bridge bound to
    /// `127.0.0.1:<configured_port>` (falling back to `:0` if that start fails) and
    /// automatically restarts the listener if `configured_port` changes while running.
    pub fn start_loopback_configured_port(
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
    ) -> Result<Self, HarnessError> {
        let preferred_port = manager.configured_port();
        let preferred_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), preferred_port);
        match Self::start_with_port_watch(
            preferred_addr,
            Arc::clone(&manager),
            Arc::clone(&handler),
            true,
        ) {
            Ok(server) => Ok(server),
            Err(_) if preferred_port != 0 => {
                let fallback_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
                Self::start_with_port_watch(fallback_addr, manager, handler, true)
            }
            Err(err) => Err(err),
        }
    }

    /// Starts the LAN-accessible HTTPS JSON + SSE remote bridge bound to
    /// `0.0.0.0:<configured_port>` (default `41478`, falling back to a free ephemeral port
    /// if that start fails), advertising the detected non-loopback LAN IPv4 address.
    pub fn start_lan(
        manager: Arc<RemoteControlManager>,
        handler: Arc<dyn RemoteCommandHandler>,
    ) -> Result<Self, HarnessError> {
        let preferred_port = manager.configured_port();
        let preferred_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), preferred_port);
        match Self::start_with_port_watch(
            preferred_addr,
            Arc::clone(&manager),
            Arc::clone(&handler),
            true,
        ) {
            Ok(server) => Ok(server),
            Err(_) if preferred_port != 0 => {
                let fallback_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
                Self::start_with_port_watch(fallback_addr, manager, handler, true)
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
        conversation_id: Option<String>,
        session_id: Option<String>,
        payload: Value,
    ) -> RemoteBridgeEvent {
        self.manager
            .publish_event(event_type, conversation_id, session_id, payload)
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

/// `approvals` has what each approval was about, by the sequence of its event. Context shown to the
/// model stays on this computer: it holds system prompts and unsaved text of the editor. Only the
/// note that a person approved nothing but criteria is for people as well.
fn project_remote_timeline_events(
    events: &[AgentEventEnvelope],
    approvals: &BTreeMap<u64, String>,
) -> Vec<RemoteTimelineEvent> {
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
            } if is_criteria_only_note(provenance) => Some((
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
                turn_id,
                content,
                metadata,
            } => Some((
                "message",
                "User",
                content.clone(),
                "success",
                Some(turn_id.as_str()),
                json!({
                    "role": "user",
                    "content": content,
                    "messageId": SentMessage::of(turn_id, metadata.as_ref()).into_id(),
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
            AgentEvent::ApprovalRequest { request } => {
                let line = approvals
                    .get(&env.sequence)
                    .cloned()
                    .unwrap_or_else(|| approval_line(None, request, None));
                Some((
                    "tool_consent",
                    "",
                    line.clone(),
                    "waiting",
                    Some(request.turn_id.as_str()),
                    json!({
                        "toolName": request.tool,
                        "actionId": request.action_id,
                        "description": line,
                    }),
                ))
            }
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

/// The phone names the turn, so that a message it sends again is known.
fn sent_turn_id(request: &Value, field: &str) -> Result<String, RemoteError> {
    let Some(id) = request.get(field).filter(|id| !id.is_null()) else {
        return Ok(new_turn_id());
    };
    let is_id_char = |c: char| c.is_ascii_alphanumeric() || c == '-';
    id.as_str()
        .filter(|id| (1..=128).contains(&id.len()) && id.chars().all(is_id_char))
        .map(str::to_owned)
        .ok_or_else(|| RemoteError::invalid_request(format!("`{field}` is not a turn id")))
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

fn parse_conversation_id(obj: &Value, field: &str) -> Result<ConversationId, RemoteError> {
    let raw = required_non_empty_str(obj, field)?;
    ConversationId::new(raw).map_err(product_to_remote_error)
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

/// What the approval runs, short enough for the card on the phone, and whether that is all of it.
fn approval_description(pending: &PendingApproval) -> (String, bool) {
    let mut text = pending.description();
    if let Some((end, _)) = text.char_indices().nth(MAX_APPROVAL_DESCRIPTION_CHARS) {
        let hidden = text[end..].chars().count();
        text.truncate(end);
        text.push_str(&format!("…\n（还有 {hidden} 个字，请在电脑上批准）"));
        return (text, false);
    }
    (text, true)
}

/// Names the request together with what it showed, so an answer cannot approve anything else.
fn approval_request_id(pending: &PendingApproval) -> String {
    let req = &pending.request;
    let id = remote_request_id(&req.turn_id, &req.action_id, req.version);
    format!("{id}:{}", pending.digest())
}

/// What a client answers with. The id alone may name another request by the time the answer arrives.
pub(crate) fn remote_request_id(turn_id: &str, id: &str, version: u64) -> String {
    format!("{turn_id}:{id}:{version}")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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

fn answered_so_far(
    first_answers: &FirstAnswers,
    conversation_id: &ConversationId,
    request: &InteractionRequest,
) -> Vec<AskUserAnswer> {
    match first_answers.get(conversation_id) {
        Some((id, answers)) if *id == interaction_request_id(request, 0) => answers.clone(),
        _ => Vec::new(),
    }
}

fn harness_to_remote_error(err: HarnessError) -> RemoteError {
    match err {
        HarnessError::AlreadyAnswered => RemoteError::not_found(err.to_string()),
        HarnessError::AnswerFirst | HarnessError::MessageIdInUse => RemoteError::invalid_request(err.to_string()),
        HarnessError::Storage(product) => product_to_remote_error(product),
        HarnessError::Remote(remote) => remote,
        HarnessError::MessageRefused(err) => harness_to_remote_error(*err),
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
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpStream};
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use lilia_platform::power::active_keep_awake_count;
    use lilia_plugin_remote::{
        AndroidEndpoint, PROTOCOL_VERSION, PairDeviceInput, RemoteDispatchEnvelope,
        sign_remote_request,
    };
    use mutsuki_agent_contracts::{
        AgentEvent, AgentEventEnvelope, AgentEventMeta, ContextInjectionPlacement,
        ContextProvenance,
    };
    use serde_json::{Value, json};
    use tempfile::tempdir;

    use crate::{LiliaHarnessRuntime, LiliaMode};

    #[test]
    fn context_of_a_plugin_stays_on_this_computer_whatever_its_id() {
        let shown = |kind: &str| {
            let event = AgentEventEnvelope {
                session_id: "session".into(),
                sequence: 1,
                meta: AgentEventMeta::new("event", "test"),
                event: AgentEvent::ContextInjected {
                    turn_id: "turn".into(),
                    text: "text".into(),
                    provenance: ContextProvenance::new(
                        "lilia.approval.criteria_only",
                        kind,
                        "call",
                        "1",
                    ),
                    placement: ContextInjectionPlacement::Trailing,
                },
            };
            super::project_remote_timeline_events(&[event], &BTreeMap::new()).len()
        };
        assert_eq!(shown("approval"), 1);
        assert_eq!(shown("context_provider"), 0);
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }

    /// A free port below the ephemeral range, checked without ever listening on it: a child process
    /// forked by a parallel test would keep a probe listener open after it is dropped here.
    fn unused_port() -> u16 {
        const FIRST: u16 = 20_000;
        const COUNT: u16 = 12_000;
        static OFFSET: AtomicU16 = AtomicU16::new(0);
        let process_offset = (std::process::id() % 750) as u16 * 16;
        (0..COUNT)
            .map(|_| {
                let offset = OFFSET.fetch_add(1, Ordering::Relaxed);
                FIRST + (process_offset + offset % COUNT) % COUNT
            })
            .find(|port| TcpStream::connect((Ipv4Addr::LOCALHOST, *port)).is_err())
            .expect("a free port")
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
        let conversation = runtime
            .create_conversation(Some(&project.id), "SSE Live Task")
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
        let sse_ts = now_ms();
        let sse_req = format!(
            "GET /events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nX-Lilia-Timestamp: {sse_ts}\r\nX-Lilia-Signature: {}\r\nAccept: text/event-stream\r\n\r\n",
            bridge.local_addr(),
            sign_remote_request(&token, sse_ts, b""),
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
            json!({ "type": "chat.interrupt", "taskId": conversation.id.as_str() }),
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
        assert!(cancel_frame.contains(conversation.id.as_str()));

        let conversation_frame = read_sse_frame(&mut sse_reader).expect("task.updated sse frame");
        assert!(conversation_frame.contains("event: task.updated"));
        assert!(conversation_frame.contains(conversation.id.as_str()));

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
    fn start_lan_uses_configured_port_and_falls_back_on_conflict() {
        let dir = tempdir().expect("tempdir");
        let runtime = LiliaHarnessRuntime::open_in_dir(dir.path(), LiliaMode::Standard)
        .expect("open runtime");
        let conflict = std::net::TcpListener::bind("0.0.0.0:0").expect("bind ephemeral port");
        let busy_port = conflict.local_addr().expect("busy local addr").port();

        let status = runtime
            .remote_manager()
            .set_configured_port(busy_port)
            .expect("persist configured port");
        assert_eq!(status.configured_port, busy_port);

        // With busy_port occupied, start_lan falls back to an ephemeral free port.
        let fallback_bridge = super::RemoteBridgeServer::start_lan(
            runtime.remote_manager(),
            runtime.remote_handler(),
        )
        .expect("start_lan fallback on bind conflict");
        assert_ne!(fallback_bridge.local_addr().port(), busy_port);
        fallback_bridge.shutdown();

        let free_port = unused_port();
        runtime
            .remote_manager()
            .set_configured_port(free_port)
            .expect("persist free port");
        let fixed_bridge = super::RemoteBridgeServer::start_lan(
            runtime.remote_manager(),
            runtime.remote_handler(),
        )
        .expect("start_lan configured port");
        assert_eq!(fixed_bridge.local_addr().port(), free_port);

        // A LAN bridge hands out an encrypted address together with the certificate to pin.
        runtime.remote_set_host_enabled(true).expect("host on");
        let ticket = runtime
            .remote_start_pairing(&fixed_bridge.bridge_url())
            .expect("start pairing");
        assert!(ticket.bridge_url.starts_with("https://"));
        assert!(ticket.certificate_fingerprint.is_some());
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

        let runtime = LiliaHarnessRuntime::open_in_dir(dir.path(), LiliaMode::Code)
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
                models: vec![
                    "claude-sonnet-4-6".into(),
                    "claude-3-5-haiku-20241022".into(),
                ],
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
                .list_conversations()
                .expect("list_tasks")
                .into_iter()
                .all(|t| t.id.as_str() != created_id)
        );
    }

    #[test]
    fn live_bridge_restarts_when_configured_port_changes() {
        let dir = tempdir().expect("tempdir");
        let runtime = LiliaHarnessRuntime::open_in_dir(dir.path(), LiliaMode::Standard)
        .expect("open runtime");

        let port1 = unused_port();
        let port2 = unused_port();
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
        // A child forked by a parallel test can hold the old listener until it execs.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port1)).is_ok() {
            assert!(
                std::time::Instant::now() < deadline,
                "old port must be closed after live restart"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        bridge.shutdown();
    }
}
