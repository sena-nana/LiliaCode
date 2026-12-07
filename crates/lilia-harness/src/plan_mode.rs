use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lilia_contracts::TaskId;
use mutsuki_agent_contracts::{
    AGENT_RUN_PROTOCOL, AgentToolDescriptor, AgentToolExecution, InteractionKind,
    InteractionRequest, InteractionResolution, ToolSideEffect,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::HarnessError;

pub const SUBMIT_PLAN_TOOL_NAME: &str = "submit_plan";
pub const PLAN_PROFILE_SUFFIX: &str = ".plan";

pub const PLAN_MODE_SYSTEM_RULE: &str = "PLAN MODE ACTIVE (READ-ONLY): You are currently in Plan Mode. Inspect files and gather context using read-only tools only. Do NOT modify files, execute shell commands, or perform mutating actions. When your plan is ready, call `submit_plan` with a clear title, Markdown plan, and structured steps so the user can approve it or request revisions.";

/// Returns the profile ID corresponding to Plan Mode for a base profile ID.
pub fn plan_profile_id_for(base_profile_id: &str) -> String {
    if base_profile_id.ends_with(PLAN_PROFILE_SUFFIX) {
        base_profile_id.to_owned()
    } else {
        format!("{base_profile_id}{PLAN_PROFILE_SUFFIX}")
    }
}

/// Strips the `.plan` suffix if present, returning the base profile ID.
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
        "Submit a structured implementation plan for user review. Approval exits Plan Mode and unlocks execution tools; rejection with feedback keeps Plan Mode active so you can revise the plan.",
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
/// Resolving a `submit_plan` interaction with this payload exits Plan Mode for the task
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

/// Durable, thread-safe registry of tasks currently in read-only Plan Mode.
pub struct PlanModeRegistry {
    path: Option<PathBuf>,
    tasks: Mutex<BTreeSet<String>>,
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
            tasks: Mutex::new(BTreeSet::new()),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, HarnessError> {
        let path = path.as_ref().to_path_buf();
        let initial = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str::<BTreeSet<String>>(&raw).unwrap_or_default()
        } else {
            BTreeSet::new()
        };
        Ok(Self {
            path: Some(path),
            tasks: Mutex::new(initial),
        })
    }

    pub fn is_enabled(&self, task_id: &TaskId) -> bool {
        self.tasks
            .lock()
            .map(|guard| guard.contains(task_id.as_str()))
            .unwrap_or(false)
    }

    pub fn set_enabled(&self, task_id: &TaskId, enabled: bool) -> Result<(), HarnessError> {
        let snapshot = {
            let mut guard = self
                .tasks
                .lock()
                .map_err(|_| HarnessError::Runtime("plan mode registry mutex poisoned".into()))?;
            if enabled {
                guard.insert(task_id.as_str().to_owned());
            } else {
                guard.remove(task_id.as_str());
            }
            guard.clone()
        };
        self.persist(&snapshot)
    }

    pub fn remove_task(&self, task_id: &TaskId) -> Result<(), HarnessError> {
        self.set_enabled(task_id, false)
    }

    fn persist(&self, snapshot: &BTreeSet<String>) -> Result<(), HarnessError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let encoded = serde_json::to_string_pretty(snapshot)?;
        std::fs::write(path, encoded)?;
        Ok(())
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
}
