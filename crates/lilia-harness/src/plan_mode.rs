use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lilia_contracts::ConversationId;
use mutsuki_agent_contracts::{
    AGENT_RUN_PROTOCOL, AgentToolDescriptor, AgentToolExecution, InteractionKind,
    InteractionRequest, InteractionResolution, ToolSideEffect,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{HarnessError, saved_file};

pub const SUBMIT_PLAN_TOOL_NAME: &str = "submit_plan";
pub const PLAN_PROFILE_SUFFIX: &str = ".plan";

/// Returns the `<system-reminder>` text injected into Trailing context while Plan Mode is active.
pub fn plan_mode_active_reminder() -> &'static str {
    lilia_contracts::harness_plan_mode_active_reminder()
}

/// Returns the `<system-reminder>` text injected into Trailing context when a plan is approved.
pub fn plan_mode_approved_reminder() -> &'static str {
    lilia_contracts::harness_plan_mode_approved_reminder()
}

/// Returns the one-shot `<system-reminder>` text injected into Trailing context when the user
/// manually exits Plan Mode without going through `submit_plan` approval.
pub fn plan_mode_exited_reminder() -> &'static str {
    lilia_contracts::harness_plan_mode_exited_reminder()
}

/// Returns `true` when `tool_name` (or its descriptor side effect) must be blocked at runtime
/// while Plan Mode is active so read-only safety holds without removing tools from the KV-cached
/// static tool list.
pub fn is_mutating_tool_blocked_in_plan_mode(
    tool_name: &str,
    descriptor: Option<&AgentToolDescriptor>,
) -> bool {
    // Durable memory mutators declare `ToolSideEffect::None` so normal turns do not prompt
    // for workspace-write approval, yet read-only Plan Mode must block persistent memory writes.
    if tool_name == "memory.save" {
        return true;
    }
    match descriptor {
        Some(desc) => matches!(
            desc.side_effect,
            ToolSideEffect::WorkspaceWrite | ToolSideEffect::ExternalWrite
        ),
        // Fail closed when tool descriptor metadata is unavailable.
        None => true,
    }
}

/// Strips the `.plan` suffix if present on legacy persisted sessions, returning the base profile ID.
pub fn base_profile_id_for(profile_id: &str) -> &str {
    profile_id
        .strip_suffix(PLAN_PROFILE_SUFFIX)
        .unwrap_or(profile_id)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSubmissionStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSubmission {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub plan: String,
    #[serde(default)]
    pub steps: Vec<PlanSubmissionStep>,
    #[serde(default)]
    pub risks: Vec<String>,
}

/// Builds the Mutsuki [`AgentToolDescriptor`] for `submit_plan`, producing an interactive
/// [`InteractionKind::PlanConfirm`] approval request.
pub fn submit_plan_tool_descriptor() -> AgentToolDescriptor {
    let mut descriptor = AgentToolDescriptor::new(
        SUBMIT_PLAN_TOOL_NAME,
        AGENT_RUN_PROTOCOL,
        "Submit a structured implementation plan for user review (in Plan Mode, or when proposing a cross-boundary architectural alternative before editing). Approval unlocks execution tools; revision feedback returns to planning without mutating files.",
    );
    descriptor.side_effect = ToolSideEffect::None;
    descriptor.requires_approval = false;
    descriptor.execution = AgentToolExecution::Interaction {
        interaction_kind: InteractionKind::PlanConfirm,
    };
    descriptor.input_schema = json!({
        "type": "object",
        "required": ["title", "plan"],
        "properties": {
            "title": {
                "type": "string",
                "description": "Concise title of the proposed plan."
            },
            "summary": {
                "type": "string",
                "description": "Brief executive summary of the plan."
            },
            "plan": {
                "type": "string",
                "description": "Full Markdown plan describing proposed changes, rationale, and verification."
            },
            "steps": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["title"],
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "detail": { "type": "string" }
                    }
                }
            },
            "risks": {
                "type": "array",
                "items": { "type": "string" }
            }
        }
    });
    descriptor.output_schema = json!({
        "type": "object",
        "properties": {
            "decision": { "type": "string", "enum": ["approved", "revise", "cancelled"] },
            "approved": { "type": "boolean" },
            "feedback": { "type": "string" },
            "note": { "type": "string" }
        }
    });
    descriptor
}

/// Parses an [`InteractionRequest`] into a structured [`PlanSubmission`] when it represents
/// a `submit_plan` / [`InteractionKind::PlanConfirm`] request.
pub fn parse_plan_submission(request: &InteractionRequest) -> Option<PlanSubmission> {
    if request.kind != InteractionKind::PlanConfirm
        && request.source_tool.as_deref() != Some(SUBMIT_PLAN_TOOL_NAME)
    {
        return None;
    }

    let title = request
        .options
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Implementation Plan")
        .to_owned();
    let summary = request
        .options
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let plan = request
        .options
        .get("plan")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(request.prompt.trim())
        .to_owned();
    let steps = request
        .options
        .get("steps")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    if let Some(text) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        return Some(PlanSubmissionStep {
                            id: None,
                            title: text.to_owned(),
                            detail: None,
                        });
                    }
                    let step_title = item
                        .get("title")
                        .or_else(|| item.get("step"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?;
                    Some(PlanSubmissionStep {
                        id: item
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        title: step_title.to_owned(),
                        detail: item
                            .get("detail")
                            .or_else(|| item.get("description"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let risks = request
        .options
        .get("risks")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    Some(PlanSubmission {
        title,
        summary,
        plan,
        steps,
        risks,
    })
}

/// Builds an [`InteractionResolution`] approving a submitted plan.
///
/// Resolving a `submit_plan` interaction with this payload exits Plan Mode for the conversation
/// and allows the resumed turn to proceed with normal mode tools.
pub fn approve_plan_resolution(
    request: &InteractionRequest,
    note: Option<String>,
) -> InteractionResolution {
    approve_edited_plan_resolution(request, None, note)
}

/// Builds an [`InteractionResolution`] approving a submitted plan, optionally carrying
/// user-edited plan markdown back to the execution model.
pub fn approve_edited_plan_resolution(
    request: &InteractionRequest,
    edited_plan: Option<String>,
    note: Option<String>,
) -> InteractionResolution {
    let mut payload = json!({
        "decision": "approved",
        "approved": true,
    });
    if let Some(edited) = edited_plan.filter(|p| !p.trim().is_empty())
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("edited_plan".into(), Value::String(edited));
    }
    if let Some(note) = note.filter(|n| !n.trim().is_empty())
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("note".into(), Value::String(note));
    }
    InteractionResolution {
        session_id: request.session_id.clone(),
        turn_id: request.turn_id.clone(),
        version: request.version,
        interaction_id: request.interaction_id.clone(),
        accepted: true,
        response: payload,
    }
}

/// Builds an [`InteractionResolution`] rejecting a submitted plan with revision feedback.
///
/// Keeps `accepted = true` so Mutsuki `AgentLoop` delivers the feedback tool result back to the
/// model in the same turn while keeping Plan Mode active (read-only) so the model revises the plan.
pub fn reject_plan_with_feedback_resolution(
    request: &InteractionRequest,
    feedback: impl Into<String>,
) -> InteractionResolution {
    InteractionResolution {
        session_id: request.session_id.clone(),
        turn_id: request.turn_id.clone(),
        version: request.version,
        interaction_id: request.interaction_id.clone(),
        accepted: true,
        response: json!({
            "decision": "revise",
            "approved": false,
            "feedback": feedback.into(),
        }),
    }
}

/// Returns `true` when `resolution` approves a `PlanConfirm` / `submit_plan` interaction.
pub fn resolution_approves_plan(
    pending: &[InteractionRequest],
    resolution: &InteractionResolution,
) -> bool {
    if !resolution.accepted {
        return false;
    }
    let is_plan_confirm = pending.iter().any(|req| {
        req.interaction_id == resolution.interaction_id
            && (req.kind == InteractionKind::PlanConfirm
                || req.source_tool.as_deref() == Some(SUBMIT_PLAN_TOOL_NAME))
    });
    if !is_plan_confirm {
        return false;
    }
    let explicitly_approved = resolution.response.get("approved").and_then(Value::as_bool);
    let decision = resolution
        .response
        .get("decision")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    match (explicitly_approved, decision.as_deref()) {
        (Some(false), _) | (_, Some("revise" | "reject" | "rejected" | "cancel" | "cancelled")) => {
            false
        }
        (Some(true), _) | (_, Some("approve" | "approved")) => true,
        // Plain `accepted: true` without rejection marker on a PlanConfirm interaction approves it.
        (None, None) => true,
        (None, Some(_)) => false,
    }
}

#[derive(Clone, Default)]
struct PlanModeState {
    active: BTreeSet<String>,
    had_active_turn: BTreeSet<String>,
    pending_exit_reminders: BTreeSet<String>,
}

impl PlanModeState {
    fn forget(&mut self, conversation_id: &ConversationId) {
        let key = conversation_id.as_str();
        self.active.remove(key);
        self.had_active_turn.remove(key);
        self.pending_exit_reminders.remove(key);
    }
}

/// Durable, thread-safe state machine tracking conversations in read-only Plan Mode and one-shot
/// manual exit transitions (`plan_modes.json` persists `active` conversation IDs only).
pub struct PlanModeRegistry {
    path: Option<PathBuf>,
    state: Mutex<PlanModeState>,
}

impl Default for PlanModeRegistry {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl PlanModeRegistry {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Mutex::new(PlanModeState::default()),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, HarnessError> {
        let path = path.as_ref().to_path_buf();
        let active = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str::<BTreeSet<String>>(&raw).unwrap_or_default()
        } else {
            BTreeSet::new()
        };
        // Persisted active Plan Mode conversations from a prior run may already have turns in their
        // session history, so seed `had_active_turn` to preserve manual exit notifications.
        let had_active_turn = active.clone();
        Ok(Self {
            path: Some(path),
            state: Mutex::new(PlanModeState {
                active,
                had_active_turn,
                pending_exit_reminders: BTreeSet::new(),
            }),
        })
    }

    pub fn is_enabled(&self, conversation_id: &ConversationId) -> bool {
        self.state
            .lock()
            .map(|guard| guard.active.contains(conversation_id.as_str()))
            .unwrap_or(false)
    }

    /// Marks that `conversation_id` has executed at least one turn while Plan Mode is active.
    pub fn mark_active_turn(&self, conversation_id: &ConversationId) {
        if let Ok(mut guard) = self.state.lock()
            && guard.active.contains(conversation_id.as_str())
        {
            guard
                .had_active_turn
                .insert(conversation_id.as_str().to_owned());
        }
    }

    pub fn set_enabled(
        &self,
        conversation_id: &ConversationId,
        enabled: bool,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.as_str();
        self.change(|state| {
            if enabled {
                state.active.insert(key.to_owned());
                state.pending_exit_reminders.remove(key);
            } else {
                let was_active = state.active.remove(key);
                let had_turn = state.had_active_turn.remove(key);
                if was_active && had_turn {
                    state.pending_exit_reminders.insert(key.to_owned());
                }
            }
        })
    }

    /// Exits Plan Mode via explicit `submit_plan` approval without queuing a manual exit reminder.
    pub fn approve_and_exit(&self, conversation_id: &ConversationId) -> Result<(), HarnessError> {
        self.change(|state| state.forget(conversation_id))
    }

    /// Restores active Plan Mode state after an aborted/failed plan approval attempt, even if it
    /// cannot be saved: the conversation must not go on with more permission.
    pub fn restore_active(&self, conversation_id: &ConversationId) -> Result<(), HarnessError> {
        let key = conversation_id.as_str();
        let restore = |state: &mut PlanModeState| {
            state.active.insert(key.to_owned());
            state.had_active_turn.insert(key.to_owned());
            state.pending_exit_reminders.remove(key);
        };
        let saved = self.change(restore);
        if saved.is_err()
            && let Ok(mut state) = self.state.lock()
        {
            restore(&mut state);
        }
        saved
    }

    /// Exits Plan Mode like [`Self::approve_and_exit`], for the time being: until the exit is kept,
    /// dropping it restores the state from before.
    pub(crate) fn exit_until_dropped<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> Result<PlanModeExit<'a>, HarnessError> {
        let exit = PlanModeExit {
            modes: self,
            conversation_id,
            restores: self.is_enabled(conversation_id),
        };
        self.approve_and_exit(conversation_id)?;
        Ok(exit)
    }

    /// Consumes a pending one-shot manual Plan Mode exit reminder for `conversation_id`.
    pub fn take_pending_exit_reminder(&self, conversation_id: &ConversationId) -> bool {
        self.state
            .lock()
            .map(|mut guard| {
                guard
                    .pending_exit_reminders
                    .remove(conversation_id.as_str())
            })
            .unwrap_or(false)
    }

    pub fn remove_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<(), HarnessError> {
        self.change(|state| state.forget(conversation_id))
    }

    /// If the file cannot be written, nothing changes.
    fn change(&self, change: impl FnOnce(&mut PlanModeState)) -> Result<(), HarnessError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| HarnessError::Runtime("plan mode registry mutex poisoned".into()))?;
        let mut changed = state.clone();
        change(&mut changed);
        if let Some(path) = &self.path
            && changed.active != state.active
        {
            saved_file::save(path, "计划模式", &changed.active)?;
        }
        *state = changed;
        Ok(())
    }
}

pub(crate) struct PlanModeExit<'a> {
    modes: &'a PlanModeRegistry,
    conversation_id: &'a ConversationId,
    restores: bool,
}

impl PlanModeExit<'_> {
    pub(crate) fn keep(mut self) {
        self.restores = false;
    }
}

impl Drop for PlanModeExit<'_> {
    fn drop(&mut self) {
        if self.restores {
            let _ = self.modes.restore_active(self.conversation_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::AgentPermissionMode;

    use super::*;

    #[test]
    fn plan_submission_parses_and_classifies_approval_vs_revision() {
        let req = InteractionRequest {
            session_id: "sess-p".into(),
            turn_id: "turn-p".into(),
            version: 3,
            interaction_id: "call-plan-1".into(),
            kind: InteractionKind::PlanConfirm,
            source_tool: Some(SUBMIT_PLAN_TOOL_NAME.into()),
            permission_mode: AgentPermissionMode::ReadOnly,
            prompt: "Confirm plan?".into(),
            options: json!({
                "title": "Refactor Cache Layer",
                "summary": "Separate read/write path",
                "plan": "## Steps\n1. Add trait\n2. Wire tests",
                "steps": [
                    { "id": "s1", "title": "Add trait", "detail": "in cache.rs" },
                    { "title": "Wire tests" }
                ],
                "risks": ["Migration downtime"]
            }),
            context: None,
            details: None,
        };

        let parsed = parse_plan_submission(&req).expect("plan parses");
        assert_eq!(parsed.title, "Refactor Cache Layer");
        assert_eq!(parsed.steps.len(), 2);
        assert_eq!(parsed.risks, vec!["Migration downtime"]);

        let approved = approve_plan_resolution(&req, Some("Ship it".into()));
        assert!(resolution_approves_plan(
            std::slice::from_ref(&req),
            &approved
        ));

        let revised = reject_plan_with_feedback_resolution(&req, "Add rollback plan");
        assert!(revised.accepted);
        assert!(!resolution_approves_plan(
            std::slice::from_ref(&req),
            &revised
        ));
    }

    #[test]
    fn plan_mode_stays_on_if_its_end_cannot_be_saved() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("plan_modes.json");
        let registry = PlanModeRegistry::open(&path).unwrap();
        let planned = ConversationId::new("planned").unwrap();
        registry.set_enabled(&planned, true).unwrap();
        let exit = registry.exit_until_dropped(&planned).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        drop(exit);
        assert!(registry.is_enabled(&planned));
        assert!(registry.set_enabled(&planned, false).is_err());
        assert!(registry.remove_conversation(&planned).is_err());
        assert!(registry.is_enabled(&planned));

        std::fs::remove_dir(&path).unwrap();
        registry.set_enabled(&planned, false).unwrap();
        let reopened = PlanModeRegistry::open(&path).unwrap();
        assert!(!reopened.is_enabled(&planned));
    }

    #[test]
    fn plan_mode_state_machine_tracks_one_shot_manual_exit_only_after_active_turn() {
        let registry = PlanModeRegistry::in_memory();
        let tid = ConversationId::new("task-sm-1").unwrap();

        // 1. Enable then disable before any turn runs -> no pending manual exit reminder.
        registry.set_enabled(&tid, true).unwrap();
        registry.set_enabled(&tid, false).unwrap();
        assert!(!registry.take_pending_exit_reminder(&tid));

        // 2. Enable, run an active turn, then manually disable -> one-shot exit reminder queued.
        registry.set_enabled(&tid, true).unwrap();
        registry.mark_active_turn(&tid);
        registry.set_enabled(&tid, false).unwrap();
        assert!(registry.take_pending_exit_reminder(&tid));
        assert!(!registry.take_pending_exit_reminder(&tid));

        // 3. Enable, run an active turn, then approve_and_exit -> no manual exit reminder.
        registry.set_enabled(&tid, true).unwrap();
        registry.mark_active_turn(&tid);
        registry.approve_and_exit(&tid).unwrap();
        assert!(!registry.take_pending_exit_reminder(&tid));
    }
}
