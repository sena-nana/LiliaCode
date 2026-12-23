use serde::{Deserialize, Serialize};

/// Checked-in JSON authority for legacy/desktop agent-debug contract discovery.
pub const AGENT_DEBUG_CONTRACT_JSON: &str = include_str!("../contracts/agent-debug-contract.json");

/// Active wire protocol identifier for native desktop agent-debug v2 sessions.
pub const AGENT_DEBUG_PROTOCOL_V2: &str = "lilia-agent-debug-v2";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentDebugTheme {
    Light,
    Dark,
}

impl AgentDebugTheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// Typed `lilia-agent-debug-v2` request command over the local TCP line protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
pub enum AgentDebugRequest {
    Observe,
    UiSnapshot,
    UiClick {
        #[serde(rename = "targetId")]
        target_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    UiInput {
        #[serde(rename = "targetId")]
        target_id: String,
        text: String,
    },
    UiInputFrame {
        #[serde(rename = "targetId")]
        target_id: String,
        text: String,
    },
    ResizePanelFrame {
        extent: String,
    },
    SetTheme {
        theme: String,
    },
    Capture {
        path: String,
    },
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentDebugTargetKind {
    Dialog,
    Tab,
    TextInput,
    List,
    Panel,
    Switch,
    Checkbox,
    Slider,
    Combobox,
    Button,
}

impl AgentDebugTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dialog => "dialog",
            Self::Tab => "tab",
            Self::TextInput => "text-input",
            Self::List => "list",
            Self::Panel => "panel",
            Self::Switch => "switch",
            Self::Checkbox => "checkbox",
            Self::Slider => "slider",
            Self::Combobox => "combobox",
            Self::Button => "button",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDebugSnapshotTarget {
    pub id: String,
    pub kind: AgentDebugTargetKind,
    pub visible: bool,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDebugUiSnapshot {
    pub targets: Vec<AgentDebugSnapshotTarget>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDebugObservation {
    pub active_mode: String,
    pub active_tab: String,
    pub active_settings_section: String,
    pub theme: String,
    pub active_project_id: String,
    #[serde(rename = "activeTaskId")]
    pub active_conversation_id: String,
    pub project_count: usize,
    pub task_count: usize,
    pub timeline_entry_count: usize,
    pub timeline_event_count: usize,
    pub pending_approval_count: usize,
    pub provider_ready: bool,
    pub cache_hit_label: String,
    pub draft_length: usize,
    pub inspector_visible: bool,
    pub inspector_width_px: u32,
    pub activity_focus_id: String,
    pub diff_split_layout: bool,
    pub workspace_file_count: usize,
    pub toast_visible: bool,
    pub toast_message: String,
    pub browser_available: bool,
    pub browser_tab_count: usize,
    pub remote_host_enabled: bool,
    pub remote_state: String,
    pub remote_pairing_active: bool,
    pub remote_device_count: usize,
    pub plugin_count: usize,
    pub runtime_scope_count: usize,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDebugCaptureResult {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub unique_colors: usize,
    pub nonclear_ratio: f32,
    pub non_background_pixels: u64,
    pub mean_luminance: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDebugResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<AgentDebugObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<AgentDebugUiSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    #[serde(flatten)]
    pub capture: Option<AgentDebugCaptureResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl AgentDebugResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            protocol: None,
            observation: None,
            snapshot: None,
            duration_ms: None,
            capture: None,
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            protocol: None,
            observation: None,
            snapshot: None,
            duration_ms: None,
            capture: None,
            error: Some(error.into()),
        }
    }

    pub fn with_protocol(mut self, protocol: impl Into<String>) -> Self {
        self.protocol = Some(protocol.into());
        self
    }

    pub fn with_observation(mut self, observation: AgentDebugObservation) -> Self {
        self.observation = Some(observation);
        self
    }

    pub fn with_snapshot(mut self, snapshot: AgentDebugUiSnapshot) -> Self {
        self.snapshot = Some(snapshot);
        self
    }

    pub fn with_duration_ms(mut self, duration_ms: f64) -> Self {
        self.duration_ms = Some(duration_ms);
        self
    }

    pub fn with_capture(mut self, capture: AgentDebugCaptureResult) -> Self {
        self.capture = Some(capture);
        self
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn agent_debug_v2_requests_and_responses_roundtrip_wire_shape() {
        let req: AgentDebugRequest = serde_json::from_value(
            json!({ "command": "ui-click", "targetId": "lilia.workbench.new-task" }),
        )
        .expect("parse ui-click");
        assert_eq!(
            req,
            AgentDebugRequest::UiClick {
                target_id: String::from("lilia.workbench.new-task"),
                path: None,
            }
        );

        let snap_resp = AgentDebugResponse::ok().with_snapshot(AgentDebugUiSnapshot {
            targets: vec![AgentDebugSnapshotTarget {
                id: String::from("lilia.task-session.composer.input"),
                kind: AgentDebugTargetKind::TextInput,
                visible: true,
                enabled: true,
                node_id: Some(String::from("StableNodeId(1)")),
            }],
        });
        let value = serde_json::to_value(&snap_resp).expect("serialize snapshot");
        assert_eq!(value["ok"], true);
        assert_eq!(value["snapshot"]["targets"][0]["kind"], "text-input");
        assert_eq!(value["snapshot"]["targets"][0]["nodeId"], "StableNodeId(1)");

        let obs_resp = AgentDebugResponse::ok()
            .with_protocol(AGENT_DEBUG_PROTOCOL_V2)
            .with_observation(AgentDebugObservation {
                active_mode: String::from("standard"),
                active_tab: String::from("conversation"),
                inspector_width_px: 460,
                ..AgentDebugObservation::default()
            });
        let obs_val = serde_json::to_value(&obs_resp).expect("serialize observe");
        assert_eq!(obs_val["protocol"], AGENT_DEBUG_PROTOCOL_V2);
        assert_eq!(obs_val["observation"]["activeMode"], "standard");
        assert_eq!(obs_val["observation"]["inspectorWidthPx"], 460);
    }
}
