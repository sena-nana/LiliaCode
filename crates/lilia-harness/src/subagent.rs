use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use lilia_plugin_coding::{git_diff_bounded, git_status, git_worktree_add, git_worktree_remove};
use lilia_plugin_extensions::HookDecisionKind;
use lilia_plugin_project::{
    CONTEXT_PROVIDER_ID as TASK_CONTEXT_PROVIDER_ID, TaskTools, WRITE_TOOLS as TASK_WRITE_TOOLS,
    principles_context,
};
use lilia_plugin_terminal::TerminalExecutionTracker;
use lilia_plugin_workspace::{WorkspaceResolver, WorkspaceSandbox};
use mutsuki_agent_bundle::{AgentLoop, ModelGateway, SessionStore, ToolRegistry};
use mutsuki_agent_contracts::{
    AgentError, AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentMessage,
    AgentModelGenerateRequest, AgentPermissionMode, AgentRole, AgentRuntimeProfile, AgentSession,
    AgentSessionAppendRequest, AgentSessionCreateRequest, AgentSessionGetRequest,
    AgentToolApproval, AgentToolDescriptor, AgentToolExecuteRequest, AgentToolListRequest,
    AgentToolResultMetadata, AgentUsage, CONTEXT_SOURCE_PROVIDER, ContextInjectionPlacement,
    DelegationBudget, DelegationScope, PermissionDecision, PermissionDecisionKind,
    PermissionRequest, SubAgentRunStatus, SubAgentStatusUpdate, ToolSideEffect,
    ToolTargetPayloadMode,
};
use mutsuki_agent_sdk::{
    ToolBuilder, orchestration_runner, result_event, runtime_failure, task_payload,
    unsupported_protocol,
};
use mutsuki_runtime_contracts::{
    CompletionBatch, RunnerContext, RunnerDescriptor, RunnerResult, Task, TaskBatch, TaskHandle,
    TaskOutcome, WorkBatch,
};
use mutsuki_runtime_sdk::{
    PluginBuilder, ProtocolSpec, Runner, RuntimeClientRef, RuntimeResult, SdkProtocol,
    map_work_batch_entries,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast};
use uuid::Uuid;

use crate::HarnessError;
use crate::answered_by::{AnsweredBy, AnsweringModels};
use crate::checkpoint::WorkspaceCheckpointStore;
use crate::context_cache::LiliaContextPrefixOrder;
use crate::conversation_bridge::now_unix_ms;
use crate::engine::{
    ConversationModelSettingsRegistry, PromptResolver, ReasoningEffort,
    resolve_conversation_id_for_session,
};
use crate::extension_sources::ExtensionSources;
use crate::mcp_directories::{McpDirectories, McpUser};
use crate::permission_mode::{
    LiliaPermissionMode, PermissionModeRegistry, extract_command_and_paths_from_args,
    is_safe_bypass_command, runs_shell_command,
};
use crate::plan_mode::PLAN_PROFILE_SUFFIX;
use crate::profile_store::shortened_display_name;
use lilia_storage::SqliteProductStore;

pub const SUBAGENT_PLUGIN_ID: &str = "lilia.plugin.subagent";
pub const SUBAGENT_RUNNER_ID: &str = "lilia.plugin.subagent.runner";
pub const SUBAGENT_TOOL_PROTOCOL: &str = "lilia.subagent.tool/execute@1";
pub const SUBAGENT_SPAWN_TOOL_NAME: &str = "subagent.spawn";
pub const SUBAGENT_LIST_TOOL_NAME: &str = "subagent.list";
pub const SUBAGENT_CANCEL_TOOL_NAME: &str = "subagent.cancel";
pub const SUBAGENT_WAIT_TOOL_NAME: &str = "subagent.wait";
pub const SUBAGENT_SEND_MESSAGE_TOOL_NAME: &str = "subagent.send_message";

const DEFAULT_SUBAGENT_MAX_STEPS: u32 = 24;
const MAX_SUBAGENT_STEPS: u32 = 100;
const MAX_SUBAGENT_TOTAL_TOKENS: u64 = 4_000_000;
const DEFAULT_SUBAGENT_WAIT_SECS: u64 = 60;
/// `subagent.wait` holds the shared subagent runner, so long waits are split into several calls.
const MAX_SUBAGENT_WAIT_SECS: u64 = 120;
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(200);
const MAX_PARALLEL_SUBAGENTS: usize = 8;
const CHILD_SESSION_PREFIX: &str = "sess-subagent-";
const MAX_WORKTREE_DIFF_EXCERPT_BYTES: usize = 4 * 1024;

/// Thread-safe per-session workspace root overrides (used by Git worktree-isolated subagents).
#[derive(Clone, Debug, Default)]
pub struct SessionWorkspaceOverrides {
    overrides: Arc<RwLock<HashMap<String, PathBuf>>>,
}

impl SessionWorkspaceOverrides {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, session_id: impl Into<String>, path: PathBuf) {
        let key = session_id.into();
        if key.trim().is_empty() {
            return;
        }
        if let Ok(mut guard) = self.overrides.write() {
            guard.insert(key, path);
        }
    }

    pub fn unregister(&self, session_id: &str) -> Option<PathBuf> {
        self.overrides
            .write()
            .ok()
            .and_then(|mut guard| guard.remove(session_id))
    }

    pub fn resolve(&self, session_id: &str) -> Option<PathBuf> {
        self.overrides
            .read()
            .ok()
            .and_then(|guard| guard.get(session_id).cloned())
    }
}

#[derive(Clone, Debug)]
pub struct SubagentToolProtocol;

impl SdkProtocol for SubagentToolProtocol {
    const PROTOCOL_ID: &'static str = SUBAGENT_TOOL_PROTOCOL;
}

impl ProtocolSpec for SubagentToolProtocol {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentExecutionMode {
    #[default]
    AgentAsTool,
    Parallel,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentTaskSpec {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_tokens: Option<u64>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub inherit_conversation: bool,
    #[serde(default)]
    pub isolate_worktree: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSpawnRequest {
    #[serde(default)]
    pub mode: SubagentExecutionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub tasks: Vec<SubagentTaskSpec>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_tokens: Option<u64>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub inherit_conversation: bool,
    #[serde(default)]
    pub isolate_worktree: bool,
    #[serde(default)]
    pub background: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRunOutcome {
    pub subagent_id: String,
    pub child_session_id: String,
    pub role: String,
    pub status: SubAgentRunStatus,
    pub summary: String,
    pub output: String,
    pub effective_budget: DelegationBudget,
    pub effective_scope: DelegationScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_diff_summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentExecutionResult {
    pub mode: SubagentExecutionMode,
    pub runs: Vec<SubagentRunOutcome>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRecord {
    pub subagent_id: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub role: String,
    pub status: SubAgentRunStatus,
    pub summary: String,
}

/// UI-friendly live status update pushed whenever a child subagent queues, steps, or finishes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentLiveUpdate {
    pub parent_session_id: String,
    pub node: SubagentNode,
}

/// Non-blocking subscription handle for live subagent updates without requiring callers to depend on tokio.
pub struct SubagentLiveSubscription(broadcast::Receiver<SubagentLiveUpdate>);

impl SubagentLiveSubscription {
    pub fn try_recv(&mut self) -> Option<SubagentLiveUpdate> {
        loop {
            match self.0.try_recv() {
                Ok(ev) => return Some(ev),
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    }
}

/// Optional interactive approval passthrough for child subagents executing approval-gated tools.
/// Blocks until a decision arrives or `is_cancelled` turns true; `None` means nobody can decide.
pub trait SubagentApprovalBroker: Send + Sync {
    fn request_approval(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
        request: &PermissionRequest,
        input: &Value,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Option<PermissionDecisionKind>;
}

/// Custom subagent definition parsed from `.claude/agents/*.md`, `.lilia/agents/*.md`, or
/// `$LILIA_HOME/agents/*.md`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAgentDefinition {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub system_prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    pub path: PathBuf,
}

/// Discovers custom Markdown agent definitions under `$LILIA_HOME/agents/`, `~/.claude/agents/`,
/// `<workspace>/.claude/agents/`, and `<workspace>/.lilia/agents/`.
pub fn discover_custom_agents(
    lilia_home: Option<&Path>,
    user_home: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Vec<CustomAgentDefinition> {
    let mut dirs = Vec::new();
    if let Some(home) = lilia_home {
        dirs.push(home.join("agents"));
    }
    if let Some(home) = user_home {
        dirs.push(home.join(".claude").join("agents"));
    }
    if let Some(ws) = workspace_root {
        dirs.push(ws.join(".claude").join("agents"));
        dirs.push(ws.join(".lilia").join("agents"));
    }

    let mut by_key: BTreeMap<String, CustomAgentDefinition> = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|res| res.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            })
            .collect();
        paths.sort();
        for path in paths {
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(def) = parse_custom_agent_markdown(&path, &raw) {
                by_key.insert(def.name.to_ascii_lowercase(), def);
            }
        }
    }
    by_key.into_values().collect()
}

fn parse_custom_agent_markdown(path: &Path, raw: &str) -> Option<CustomAgentDefinition> {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut name: Option<String> = None;
    let mut display_name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut allowed_tools: Vec<String> = Vec::new();
    let mut model: Option<String> = None;
    let mut max_steps: Option<u32> = None;
    let mut permission_mode: Option<String> = None;
    let mut body = trimmed.to_owned();

    if let Some(rest) = trimmed.strip_prefix("---\n")
        && let Some(end_idx) = rest.find("\n---")
    {
        let fm = &rest[..end_idx];
        body = rest[end_idx + 4..].trim().to_owned();
        let mut in_tools_list = false;
        for line in fm.lines() {
            let line_trimmed = line.trim();
            if line_trimmed.is_empty() || line_trimmed.starts_with('#') {
                continue;
            }
            if in_tools_list && let Some(item) = line_trimmed.strip_prefix('-') {
                let tool = unquote_yaml(item.trim());
                if !tool.is_empty() {
                    allowed_tools.push(tool);
                }
                continue;
            }
            in_tools_list = false;
            let Some((raw_key, raw_val)) = line_trimmed.split_once(':') else {
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();
            match key.as_str() {
                "name" => {
                    let parsed = unquote_yaml(val);
                    if !parsed.is_empty() {
                        name = Some(parsed);
                    }
                }
                "display-name" | "display_name" | "displayname" => {
                    display_name = shortened_display_name(&unquote_yaml(val));
                }
                "description" => {
                    let parsed = unquote_yaml(val);
                    if !parsed.is_empty() {
                        description = Some(parsed);
                    }
                }
                "tools" | "allowed-tools" | "allowed_tools" => {
                    if val.is_empty() {
                        in_tools_list = true;
                    } else {
                        let inner = val.trim_start_matches('[').trim_end_matches(']');
                        for part in inner.split(',') {
                            let tool = unquote_yaml(part.trim());
                            if !tool.is_empty() {
                                allowed_tools.push(tool);
                            }
                        }
                    }
                }
                "model" => {
                    let parsed = unquote_yaml(val);
                    if !parsed.is_empty() {
                        model = Some(parsed);
                    }
                }
                "max_steps" | "maxsteps" | "max-steps" => {
                    if let Ok(steps) = unquote_yaml(val).parse::<u32>()
                        && steps > 0
                    {
                        max_steps = Some(steps);
                    }
                }
                "permissionmode" | "permission_mode" | "permission-mode" => {
                    let parsed = unquote_yaml(val);
                    if !parsed.is_empty() {
                        permission_mode = Some(parsed);
                    }
                }
                _ => {}
            }
        }
    }

    let fallback_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let final_name = name.unwrap_or(fallback_name);
    let system_prompt = if !body.is_empty() {
        body
    } else {
        description.clone().unwrap_or_default()
    };
    if system_prompt.is_empty() {
        return None;
    }

    Some(CustomAgentDefinition {
        name: final_name,
        display_name,
        description,
        system_prompt,
        allowed_tools,
        model,
        max_steps,
        permission_mode,
        path: path.to_path_buf(),
    })
}

fn unquote_yaml(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// UI-friendly projection of a delegated child agent run observed in session events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentNode {
    pub subagent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_event_id: Option<String>,
    pub status: SubAgentRunStatus,
    pub summary: String,
    pub event_count: usize,
}

/// One persisted transcript entry from a delegated child subagent session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentTranscriptEntry {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl SubagentNode {
    pub const fn status_label(&self) -> &'static str {
        match self.status {
            SubAgentRunStatus::Queued => "queued",
            SubAgentRunStatus::Running => "running",
            SubAgentRunStatus::Completed => "completed",
            SubAgentRunStatus::Failed => "failed",
            SubAgentRunStatus::Cancelled => "cancelled",
        }
    }
}

/// Aggregates `AgentEvent::SubAgentStatus` events into deterministic [`SubagentNode`] entries.
pub fn project_subagent_tree(events: &[AgentEventEnvelope]) -> Vec<SubagentNode> {
    let mut nodes: Vec<SubagentNode> = Vec::new();
    let mut index_by_id: BTreeMap<String, usize> = BTreeMap::new();

    for envelope in events {
        let AgentEvent::SubAgentStatus { status, .. } = &envelope.event else {
            continue;
        };
        if let Some(&idx) = index_by_id.get(&status.child_run_id) {
            let node = &mut nodes[idx];
            node.event_count += 1;
            node.status = status.status.clone();
            if !status.summary.trim().is_empty() {
                node.summary = status.summary.clone();
            }
            if node.parent_event_id.is_none() {
                node.parent_event_id = envelope.meta.parent_event_id.clone();
            }
        } else {
            let idx = nodes.len();
            index_by_id.insert(status.child_run_id.clone(), idx);
            nodes.push(SubagentNode {
                subagent_id: status.child_run_id.clone(),
                child_session_id: Some(format!("sess-subagent-{}", status.child_run_id)),
                parent_event_id: envelope.meta.parent_event_id.clone(),
                status: status.status.clone(),
                summary: status.summary.clone(),
                event_count: 1,
            });
        }
    }

    nodes
}

/// Computes effective child delegation policy by intersecting parent and child budgets/scopes
/// using Mutsuki's [`DelegationBudget::intersect`] and [`DelegationScope::intersect`].
pub fn intersect_delegation_policy(
    parent_budget: &DelegationBudget,
    child_budget: &DelegationBudget,
    parent_scope: &DelegationScope,
    requested_scope: &DelegationScope,
) -> (DelegationBudget, DelegationScope) {
    (
        parent_budget.intersect(child_budget),
        parent_scope.intersect(requested_scope),
    )
}

pub fn tool_descriptors() -> Vec<AgentToolDescriptor> {
    vec![
        routed_tool(
            SUBAGENT_SPAWN_TOOL_NAME,
            "Spawn one or more isolated child subagents with intersected budget and tool scope (supports agent_as_tool and parallel execution modes)",
            json!({
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["agent_as_tool", "parallel"],
                        "description": "Execution mode: single agent_as_tool or concurrent parallel fan-out"
                    },
                    "background": { "type": "boolean", "description": "Return immediately and keep working while the subagents run. Their results arrive automatically before the turn ends; use subagent.wait to collect them earlier." },
                    "prompt": { "type": "string", "description": "Self-contained task prompt with exact goal, constraints, and expected output format" },
                    "role": { "type": "string", "description": "Specialist role: built-in (`explorer`, `researcher`, `reviewer`, `verifier`, `architect`, `implementer`) or custom agent name from .claude/agents/*.md or .lilia/agents/*.md" },
                    "tasks": {
                        "type": "array",
                        "description": "List of child tasks to execute concurrently in parallel mode",
                        "items": {
                            "type": "object",
                            "required": ["prompt"],
                            "properties": {
                                "prompt": { "type": "string" },
                                "role": { "type": "string" },
                                "allowed_tools": { "type": "array", "items": { "type": "string" } },
                                "max_steps": { "type": "integer", "minimum": 1, "maximum": MAX_SUBAGENT_STEPS },
                                "max_total_tokens": { "type": "integer", "minimum": 1 },
                                "read_only": { "type": "boolean" },
                                "inherit_conversation": { "type": "boolean" },
                                "isolate_worktree": { "type": "boolean", "description": "Run this child inside a dedicated Git worktree" }
                            }
                        }
                    },
                    "allowed_tools": { "type": "array", "items": { "type": "string" } },
                    "max_steps": { "type": "integer", "minimum": 1, "maximum": MAX_SUBAGENT_STEPS },
                    "max_total_tokens": { "type": "integer", "minimum": 1 },
                    "read_only": { "type": "boolean" },
                    "inherit_conversation": { "type": "boolean" },
                    "isolate_worktree": { "type": "boolean", "description": "Run child subagents inside dedicated Git worktrees" }
                }
            }),
        ),
        routed_tool(
            SUBAGENT_LIST_TOOL_NAME,
            "List active and completed subagents spawned from the current session",
            json!({
                "type": "object",
                "properties": {}
            }),
        ),
        routed_tool(
            SUBAGENT_CANCEL_TOOL_NAME,
            "Cancel a running subagent by its subagent_id",
            json!({
                "type": "object",
                "required": ["subagent_id"],
                "properties": {
                    "subagent_id": { "type": "string", "description": "Subagent run ID to cancel" }
                }
            }),
        ),
        routed_tool(
            SUBAGENT_WAIT_TOOL_NAME,
            "Wait for background subagents and return the results of those that finished",
            json!({
                "type": "object",
                "properties": {
                    "subagent_ids": { "type": "array", "items": { "type": "string" }, "description": "Limit the wait to these subagents; omit to wait for all of them" },
                    "timeout_seconds": { "type": "integer", "minimum": 0, "maximum": MAX_SUBAGENT_WAIT_SECS }
                }
            }),
        ),
        routed_tool(
            SUBAGENT_SEND_MESSAGE_TOOL_NAME,
            "Send a follow-up instruction to a subagent. A running one reads it before its next step; a finished one continues in the background with its earlier context.",
            json!({
                "type": "object",
                "required": ["subagent_id", "message"],
                "properties": {
                    "subagent_id": { "type": "string" },
                    "message": { "type": "string" }
                }
            }),
        ),
    ]
}

fn routed_tool(name: &str, description: &str, input_schema: Value) -> AgentToolDescriptor {
    let mut descriptor = ToolBuilder::for_protocol::<SubagentToolProtocol>(name, description)
        .input_schema(input_schema)
        .side_effect(ToolSideEffect::None)
        .requires_approval(false)
        .build();
    descriptor.target_payload_mode = ToolTargetPayloadMode::ExecutionRequest;
    descriptor
}

pub(crate) struct StoppedSubagent {
    subagent_id: String,
    child_session_id: String,
}

struct ActiveSubagentEntry {
    record: SubagentRecord,
    parent_event_id: Option<String>,
    event_count: usize,
    cancel_flag: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    active_tool_handle: Option<TaskHandle>,
    /// Conversation (or unbound session) that spawned the run; outlives session forks and compaction.
    owner: String,
    automation: Option<String>,
    spec: SubagentTaskSpec,
    awaiting_approval: bool,
    inbox: Vec<String>,
}

impl ActiveSubagentEntry {
    fn is_active(&self) -> bool {
        matches!(
            self.record.status,
            SubAgentRunStatus::Queued | SubAgentRunStatus::Running
        )
    }
}

/// The turns that hear about a subagent, all in one conversation.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TurnsOf {
    owner: String,
    /// Whose runs they belong to, `None` for the turns of the user.
    automation: Option<String>,
}

impl TurnsOf {
    fn hear_of(&self, entry: &ActiveSubagentEntry) -> bool {
        self.owner == entry.owner && self.automation == entry.automation
    }

    /// The subagents that others started may be allowed more than a run.
    fn may_reach(&self, id: &str, entry: &ActiveSubagentEntry) -> Result<(), HarnessError> {
        if self.automation.is_none() || self.hear_of(entry) {
            return Ok(());
        }
        Err(HarnessError::Agent(format!(
            "subagent `{id}` was not started by this workflow"
        )))
    }
}

/// Which subagents of a conversation are meant.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartedBy {
    Anyone,
    /// Turns of workflow runs.
    Runs,
    /// The turn at work, or an earlier one of the same kind.
    ThisTurn,
}

/// Background runs by subagent id, and results that were not received yet.
#[derive(Default)]
struct BackgroundRuns {
    running: BTreeMap<String, TurnsOf>,
    finished: BTreeMap<TurnsOf, Vec<SubagentRunOutcome>>,
}

/// A running turn numbers the events of its session itself, so nothing else may write any. Statuses
/// wait until it ended. The lock is held while they are written, which keeps a turn from starting.
#[derive(Default)]
struct ParentStatuses {
    running_turns: BTreeSet<String>,
    pending: BTreeMap<String, Vec<PendingParentStatus>>,
}

/// While it lives, the session has a running turn.
pub(crate) struct RunningTurnGuard<'a> {
    manager: &'a SubagentManager,
    session_id: String,
}

impl Drop for RunningTurnGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut statuses) = self.manager.parent_statuses.lock() {
            statuses.running_turns.remove(&self.session_id);
            self.manager
                .write_pending_statuses(&mut statuses, &self.session_id);
        }
    }
}

#[derive(Clone)]
struct PendingParentStatus {
    parent_turn_id: Option<String>,
    parent_event_id: Option<String>,
    child_run_id: String,
    status: SubAgentRunStatus,
    summary: String,
    at_ms: i64,
}

/// `at_ms` is when it happened: the log of the parent gets it later.
fn event_meta(event_id: String, at_ms: i64) -> AgentEventMeta {
    AgentEventMeta {
        timestamp_unix_ms: u64::try_from(at_ms).unwrap_or(0),
        ..AgentEventMeta::new(event_id, SUBAGENT_PLUGIN_ID)
    }
}

const SUBAGENT_MODEL_META: &str = "subagent_model";
pub(crate) const DEFAULT_ROLE: &str = "worker";

fn session_title(role: &str) -> String {
    format!("Subagent ({role})")
}

/// Which model a subagent was started with, by its log. Applies where the log does not say what
/// answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SubagentModel {
    Recorded(AnsweredBy),
    /// The one of its conversation.
    Inherited,
    /// An older version ran it for a custom agent, which can name a model of its own.
    #[default]
    Unknown,
}

impl SubagentModel {
    pub(crate) fn of(session: &AgentSession) -> Self {
        let recorded = session.events.iter().rev().find_map(|envelope| {
            let AgentEvent::UserMessage { metadata, .. } = &envelope.event else {
                return None;
            };
            let recorded = metadata.as_ref()?.get(SUBAGENT_MODEL_META)?;
            let text = |key| recorded.get(key)?.as_str().map(str::to_owned);
            Some(Self::Recorded(AnsweredBy {
                model: text("model")?,
                provider: text("provider"),
                protocol: None,
            }))
        });
        recorded.unwrap_or_else(|| {
            let has_own_model = |role: &str| {
                role != DEFAULT_ROLE
                    && lilia_contracts::harness_subagent_role_prompt(role).is_none()
            };
            let role = session
                .title
                .as_deref()
                .and_then(|title| title.strip_prefix("Subagent (")?.strip_suffix(')'));
            match role {
                Some(role) if !has_own_model(role) => Self::Inherited,
                _ => Self::Unknown,
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SubagentHookDecision {
    Allow,
    ModifyInput(Value),
    Deny(String),
}

pub trait SubagentToolHook: Send + Sync {
    /// Called while the parent's turn still runs, which a background subagent may outlive.
    fn on_spawn(&self, _child_session_id: &str, _parent_session_id: &str) {}

    fn on_end(&self, _child_session_id: &str) {}

    fn before_tool_call(
        &self,
        tool_name: &str,
        input: &Value,
        session_id: Option<&str>,
    ) -> Result<SubagentHookDecision, AgentError>;

    /// Called right before the tool runs, after any wait for a person.
    fn before_run(
        &self,
        _tool_name: &str,
        _input: &Value,
        _session_id: Option<&str>,
    ) -> Result<(), AgentError> {
        Ok(())
    }

    fn after_tool_call(
        &self,
        _tool_name: &str,
        _input: &Value,
        _output: &Value,
        _session_id: Option<&str>,
    ) {
    }

    fn on_tool_failure(
        &self,
        _tool_name: &str,
        _input: &Value,
        _error_code: &str,
        _error_message: &str,
        _session_id: Option<&str>,
    ) {
    }

    /// Nobody waits for the tool any more, which may still have its effect.
    /// [`Self::on_tool_failure`] follows.
    fn on_abandoned(&self, _tool_name: &str, _input: &Value, _session_id: Option<&str>) {}
}

/// Diff snapshot for a preserved isolated subagent Git worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentWorktreeDiff {
    pub subagent_id: String,
    pub worktree_path: String,
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
    pub untracked: Vec<String>,
    pub diff: String,
    pub truncated: bool,
}

/// Result of merging a preserved isolated subagent worktree back into its parent workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentWorktreeMergeResult {
    pub subagent_id: String,
    pub worktree_path: String,
    pub applied_files: Vec<String>,
    pub cleaned_up: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PreservedSubagentWorktree {
    parent_session_id: String,
    worktree_path: PathBuf,
    #[serde(default)]
    base_commit: Option<String>,
}

struct ChildActiveSkillGuard {
    map: Arc<Mutex<HashMap<String, Vec<String>>>>,
    child_session_id: String,
}

impl Drop for ChildActiveSkillGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.map.lock() {
            guard.remove(&self.child_session_id);
        }
    }
}

/// Real in-process subagent execution engine orchestrating isolated child `AgentSession` turns
/// over Mutsuki's `ModelGateway`, `ToolRegistry`, and `SessionStore` with delegation policy
/// intersection, `AgentEvent::SubAgentStatus` projection, and instant abort.
pub struct SubagentManager {
    client: RuntimeClientRef,
    sessions: SessionStore,
    agent_loop: AgentLoop,
    tools: ToolRegistry,
    model: ModelGateway,
    provider_models: Arc<Mutex<BTreeMap<String, String>>>,
    terminal_execution_tracker: Arc<TerminalExecutionTracker>,
    turn_timeout: Duration,
    next_seq: AtomicU64,
    entries: Mutex<BTreeMap<String, ActiveSubagentEntry>>,
    parent_statuses: Mutex<ParentStatuses>,
    answering_models: Arc<AnsweringModels>,
    preserved_worktrees: Mutex<BTreeMap<String, PreservedSubagentWorktree>>,
    parent_sessions: Arc<RwLock<HashMap<String, String>>>,
    tool_hook: Option<Arc<dyn SubagentToolHook>>,
    extensions: Option<ExtensionSources>,
    workspace_root: Option<PathBuf>,
    workspace_resolver: Option<Arc<dyn WorkspaceResolver>>,
    session_workspace_overrides: SessionWorkspaceOverrides,
    mcp: Option<Arc<McpDirectories>>,
    task_tools: Option<TaskTools>,
    worktree_git_lock: Arc<Mutex<()>>,
    product_store: Option<Arc<SqliteProductStore>>,
    conversation_overrides: Option<Arc<ConversationModelSettingsRegistry>>,
    permission_modes: Option<Arc<PermissionModeRegistry>>,
    prompt_resolver: Option<Arc<PromptResolver>>,
    active_session_skills: Option<ActiveSessionSkillsMap>,
    live_tx: broadcast::Sender<SubagentLiveUpdate>,
    approval_broker: RwLock<Option<Arc<dyn SubagentApprovalBroker>>>,
    unattended_owners: Mutex<BTreeMap<String, usize>>,
    /// Sessions of subagents that were started while nobody watched.
    unattended_children: Mutex<HashSet<String>>,
    /// By conversation, the automation whose run was there last.
    automations: Mutex<BTreeMap<String, String>>,
    background: Mutex<BackgroundRuns>,
    background_changed: Condvar,
}

type ActiveSessionSkillsMap = Arc<Mutex<HashMap<String, Vec<String>>>>;

pub(crate) struct UnattendedGuard {
    manager: Arc<SubagentManager>,
    owner: String,
}

impl Drop for UnattendedGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.manager.unattended_owners.lock()
            && let Some(count) = guard.get_mut(&self.owner)
        {
            *count -= 1;
            if *count == 0 {
                guard.remove(&self.owner);
            }
        }
    }
}

struct SubagentEnd<'a> {
    manager: &'a SubagentManager,
    subagent_id: &'a str,
}

impl Drop for SubagentEnd<'_> {
    fn drop(&mut self) {
        self.manager.forget_turn(self.subagent_id);
    }
}

/// Everything the children of one spawn request share.
struct SpawnPlan {
    profile: AgentRuntimeProfile,
    plan_mode: bool,
    permission_mode: AgentPermissionMode,
    budget: DelegationBudget,
    scope: DelegationScope,
    inherited_summary: Option<String>,
    task_specs: Vec<SubagentTaskSpec>,
}

pub(crate) fn child_session_id(subagent_id: &str) -> String {
    format!("{CHILD_SESSION_PREFIX}{subagent_id}")
}

fn failed_outcome(
    subagent_id: String,
    spec: &SubagentTaskSpec,
    budget: &DelegationBudget,
    reason: &str,
) -> SubagentRunOutcome {
    SubagentRunOutcome {
        subagent_id,
        child_session_id: String::new(),
        role: spec
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
            .unwrap_or("worker")
            .to_owned(),
        status: SubAgentRunStatus::Failed,
        summary: reason.to_owned(),
        output: String::new(),
        effective_budget: budget.clone(),
        effective_scope: DelegationScope {
            allowed_tools: Vec::new(),
            allowed_permissions: Vec::new(),
            inherit_conversation: false,
            inherit_knowledge: false,
        },
        worktree_path: None,
        worktree_diff_summary: None,
    }
}

struct ChildLoopParams<'a> {
    subagent_id: &'a str,
    child_session_id: &'a str,
    parent_session_id: &'a str,
    parent_turn_id: Option<&'a str>,
    parent_call_id: Option<&'a str>,
    role: &'a str,
    child_profile: &'a AgentRuntimeProfile,
    child_system_instructions: &'a [String],
    child_prompt: &'a str,
    prior_messages: &'a [AgentMessage],
    child_tools: &'a [AgentToolDescriptor],
    child_tool_map: &'a BTreeMap<String, AgentToolDescriptor>,
    child_permission_mode: AgentPermissionMode,
    write_permitted: bool,
    isolated_worktree: bool,
    effective_budget: &'a DelegationBudget,
    max_steps: u32,
    model_name: &'a str,
    provider_hint: Option<&'a str>,
    reasoning_effort: ReasoningEffort,
    cancel_flag: &'a Arc<AtomicBool>,
    cancel_notify: &'a Arc<Notify>,
}

impl SubagentManager {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: RuntimeClientRef,
        sessions: SessionStore,
        agent_loop: AgentLoop,
        tools: ToolRegistry,
        model: ModelGateway,
        provider_models: Arc<Mutex<BTreeMap<String, String>>>,
        terminal_execution_tracker: Arc<TerminalExecutionTracker>,
        turn_timeout: Duration,
    ) -> Self {
        let (live_tx, _) = broadcast::channel(128);
        Self {
            client,
            sessions,
            agent_loop,
            tools,
            model,
            provider_models,
            terminal_execution_tracker,
            turn_timeout,
            next_seq: AtomicU64::new(0),
            entries: Mutex::new(BTreeMap::new()),
            parent_statuses: Mutex::default(),
            answering_models: Arc::default(),
            preserved_worktrees: Mutex::new(BTreeMap::new()),
            parent_sessions: Arc::new(RwLock::new(HashMap::new())),
            tool_hook: None,
            extensions: None,
            workspace_root: None,
            workspace_resolver: None,
            session_workspace_overrides: SessionWorkspaceOverrides::new(),
            mcp: None,
            task_tools: None,
            worktree_git_lock: Arc::new(Mutex::new(())),
            product_store: None,
            conversation_overrides: None,
            permission_modes: None,
            prompt_resolver: None,
            active_session_skills: None,
            live_tx,
            approval_broker: RwLock::new(None),
            unattended_owners: Mutex::default(),
            unattended_children: Mutex::default(),
            automations: Mutex::default(),
            background: Mutex::default(),
            background_changed: Condvar::new(),
        }
    }

    pub fn subscribe_live(&self) -> SubagentLiveSubscription {
        SubagentLiveSubscription(self.live_tx.subscribe())
    }

    pub fn with_approval_broker(self, broker: Arc<dyn SubagentApprovalBroker>) -> Self {
        self.set_approval_broker(Some(broker));
        self
    }

    pub fn set_approval_broker(&self, broker: Option<Arc<dyn SubagentApprovalBroker>>) {
        if let Ok(mut guard) = self.approval_broker.write() {
            *guard = broker;
        }
    }

    pub fn discover_custom_agents(&self, parent_session_id: &str) -> Vec<CustomAgentDefinition> {
        let ws = self
            .resolve_parent_workspace_sandbox(parent_session_id)
            .map(|s| s.root().to_path_buf());
        discover_custom_agents(
            self.lilia_home(),
            self.extensions
                .as_ref()
                .and_then(|sources| sources.user_home.as_deref()),
            ws.as_deref(),
        )
    }

    fn emit_live_update(&self, parent_session_id: &str, subagent_id: &str) {
        let Ok(guard) = self.entries.lock() else {
            return;
        };
        if let Some(entry) = guard.get(subagent_id) {
            let _ = self.live_tx.send(SubagentLiveUpdate {
                parent_session_id: parent_session_id.to_owned(),
                node: SubagentNode {
                    subagent_id: entry.record.subagent_id.clone(),
                    child_session_id: Some(entry.record.child_session_id.clone()),
                    parent_event_id: entry.parent_event_id.clone(),
                    status: entry.record.status.clone(),
                    summary: entry.record.summary.clone(),
                    event_count: entry.event_count.max(1),
                },
            });
        }
    }

    /// For the design principles of the project a session works in.
    pub(crate) fn with_task_tools(mut self, tools: Option<TaskTools>) -> Self {
        self.task_tools = tools;
        self
    }

    pub fn with_active_session_skills(
        mut self,
        active_session_skills: Arc<Mutex<HashMap<String, Vec<String>>>>,
    ) -> Self {
        self.active_session_skills = Some(active_session_skills);
        self
    }

    pub fn with_conversation_context(
        mut self,
        product_store: Option<Arc<SqliteProductStore>>,
        conversation_overrides: Arc<ConversationModelSettingsRegistry>,
    ) -> Self {
        self.product_store = product_store;
        self.conversation_overrides = Some(conversation_overrides);
        self
    }

    pub fn with_permission_modes(mut self, permission_modes: Arc<PermissionModeRegistry>) -> Self {
        self.permission_modes = Some(permission_modes);
        self
    }

    pub(crate) fn with_answering_models(mut self, models: Arc<AnsweringModels>) -> Self {
        self.answering_models = models;
        self
    }

    pub(crate) fn with_prompt_resolver(mut self, resolver: Arc<PromptResolver>) -> Self {
        self.prompt_resolver = Some(resolver);
        self
    }

    pub fn with_parent_sessions(
        mut self,
        parent_sessions: Arc<RwLock<HashMap<String, String>>>,
    ) -> Self {
        self.parent_sessions = parent_sessions;
        self
    }

    pub fn with_tool_hook(mut self, tool_hook: Arc<dyn SubagentToolHook>) -> Self {
        self.tool_hook = Some(tool_hook);
        self
    }

    fn lilia_home(&self) -> Option<&Path> {
        self.extensions
            .as_ref()
            .map(|sources| sources.lilia_home.as_path())
    }

    pub(crate) fn with_extension_sources(mut self, sources: ExtensionSources) -> Self {
        let loaded = load_worktree_index(&sources.lilia_home);
        if !loaded.is_empty()
            && let Ok(mut guard) = self.preserved_worktrees.lock()
        {
            for (k, v) in loaded {
                guard.entry(k).or_insert(v);
            }
        }
        self.extensions = Some(sources);
        self
    }

    fn persist_worktree_index(&self) {
        let Some(home) = self.lilia_home() else {
            return;
        };
        let Ok(guard) = self.preserved_worktrees.lock() else {
            return;
        };
        let _ = save_worktree_index(home, &guard);
    }

    /// The mode in which a subagent works now. `None` if the user chose none.
    fn child_mode(
        &self,
        parent_session_id: &str,
        child_session_id: &str,
    ) -> Option<LiliaPermissionMode> {
        let conversation = self.conversation_of(parent_session_id);
        let resolver = self.prompt_resolver.as_ref();
        if let (Some(resolver), Some(conversation)) = (resolver, &conversation)
            && resolver.is_plan_mode_enabled(conversation)
        {
            return Some(LiliaPermissionMode::ReadOnly);
        }
        self.permission_modes
            .as_ref()?
            .mode_of_session(conversation.as_ref(), Some(child_session_id))
    }

    fn conversation_of(&self, session_id: &str) -> Option<lilia_contracts::ConversationId> {
        resolve_conversation_id_for_session(
            self.product_store.as_deref(),
            Some(&self.parent_sessions),
            session_id,
        )
    }

    /// What the turn that starts a subagent now allows, and whether somebody watches it, holds for
    /// the subagent whatever comes after that turn.
    fn note_limits_of_child(&self, parent_session_id: &str, child_session_id: &str) {
        if let Some(modes) = &self.permission_modes
            && let Some(conversation) = self.conversation_of(parent_session_id)
        {
            modes.note_subagent(child_session_id, &conversation);
        }
        if self.is_unattended(parent_session_id)
            && let Ok(mut children) = self.unattended_children.lock()
        {
            children.insert(child_session_id.to_owned());
        }
    }

    /// Whether the user allowed `tool` for the rest of the parent's session, for this input too.
    fn parent_allows_tool(&self, parent_session_id: &str, tool: &str, input: &Value) -> bool {
        let (command, _) = extract_command_and_paths_from_args(input);
        self.permission_modes.as_ref().is_some_and(|modes| {
            resolve_conversation_id_for_session(
                self.product_store.as_deref(),
                Some(&self.parent_sessions),
                parent_session_id,
            )
            .is_some_and(|conversation_id| {
                modes.session_grant_covers(&conversation_id, tool, command.as_deref())
            })
        })
    }

    pub fn with_workspace_isolation(
        mut self,
        workspace_root: Option<PathBuf>,
        workspace_resolver: Option<Arc<dyn WorkspaceResolver>>,
        session_workspace_overrides: SessionWorkspaceOverrides,
    ) -> Self {
        self.workspace_root = workspace_root;
        self.workspace_resolver = workspace_resolver;
        self.session_workspace_overrides = session_workspace_overrides;
        self
    }

    pub(crate) fn with_mcp(mut self, mcp: Arc<McpDirectories>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    fn resolve_parent_workspace_sandbox(
        &self,
        parent_session_id: &str,
    ) -> Option<WorkspaceSandbox> {
        if let Some(resolver) = &self.workspace_resolver {
            return resolver.resolve_workspace(Some(parent_session_id)).ok();
        }
        self.workspace_root
            .as_deref()
            .and_then(|root| WorkspaceSandbox::new(root).ok())
    }

    fn owner_of(&self, session_id: &str) -> String {
        resolve_conversation_id_for_session(
            self.product_store.as_deref(),
            Some(&self.parent_sessions),
            session_id,
        )
        .map_or_else(|| session_id.to_owned(), |id| id.as_str().to_owned())
    }

    /// From now on the runs in the conversation are those of `automation`.
    pub(crate) fn note_automation(&self, conversation_id: &str, automation: &str) {
        if let Ok(mut automations) = self.automations.lock() {
            automations.insert(conversation_id.to_owned(), automation.to_owned());
        }
    }

    fn turns_in(&self, owner: String, is_of_run: bool) -> TurnsOf {
        let automations = self.automations.lock();
        let last = || automations.ok()?.get(&owner).cloned();
        TurnsOf {
            automation: is_of_run.then(|| last().unwrap_or_default()),
            owner,
        }
    }

    /// The turns that hear about a subagent that is started now.
    fn turns_of_child(&self, parent_session_id: &str, child_session_id: &str) -> TurnsOf {
        let modes = self.permission_modes.as_ref();
        let is_of_run = modes.is_some_and(|modes| modes.is_subagent_of_run(child_session_id));
        self.turns_in(self.owner_of(parent_session_id), is_of_run)
    }

    /// Whether the turn at work in `session_id` is one of a workflow run.
    fn is_turn_of_run(&self, session_id: &str) -> bool {
        self.permission_modes
            .as_ref()
            .zip(self.conversation_of(session_id))
            .is_some_and(|(modes, conversation)| modes.mode_of_run(&conversation).is_some())
    }

    pub(crate) fn turns_of(&self, session_id: &str) -> TurnsOf {
        self.turns_in(self.owner_of(session_id), self.is_turn_of_run(session_id))
    }

    /// Until the guard drops, nobody is there to answer approval requests for `conversation_id`.
    pub(crate) fn mark_unattended(self: &Arc<Self>, conversation_id: &str) -> UnattendedGuard {
        if let Ok(mut guard) = self.unattended_owners.lock() {
            *guard.entry(conversation_id.to_owned()).or_default() += 1;
        }
        UnattendedGuard {
            manager: Arc::clone(self),
            owner: conversation_id.to_owned(),
        }
    }

    /// The same as when it started holds for the session of a subagent.
    pub(crate) fn is_unattended(&self, session_id: &str) -> bool {
        if session_id.starts_with(CHILD_SESSION_PREFIX) {
            let children = self.unattended_children.lock();
            return children.is_ok_and(|children| children.contains(session_id));
        }
        let owner = self.owner_of(session_id);
        self.unattended_owners
            .lock()
            .is_ok_and(|guard| guard.contains_key(&owner))
    }

    /// Whether a subagent is active that the turn of `parent_session_id` hears about, and whether
    /// one waits for approval.
    pub(crate) fn activity(&self, parent_session_id: &str) -> (bool, bool) {
        let turns = self.turns_of(parent_session_id);
        let Ok(guard) = self.entries.lock() else {
            return (false, false);
        };
        guard
            .values()
            .filter(|entry| turns.hear_of(entry) && entry.is_active())
            .fold((false, false), |(_, waiting), entry| {
                (true, waiting || entry.awaiting_approval)
            })
    }

    pub(crate) fn has_active(&self, conversation: &lilia_contracts::ConversationId) -> bool {
        self.entries.lock().is_ok_and(|entries| {
            let mut entries = entries.values();
            entries.any(|entry| entry.owner == conversation.as_str() && entry.is_active())
        })
    }

    /// Takes the finished background results that are for the turn of `parent_session_id`, waiting
    /// up to `timeout` until nothing (of `ids`) runs.
    pub(crate) fn wait_background(
        &self,
        parent_session_id: &str,
        ids: &[String],
        timeout: Option<Duration>,
        is_cancelled: &dyn Fn() -> bool,
    ) -> (Vec<SubagentRunOutcome>, Vec<String>) {
        let turns = self.turns_of(parent_session_id);
        let deadline = timeout.map(|limit| Instant::now() + limit);
        let wanted = |id: &str| ids.is_empty() || ids.iter().any(|item| item.trim() == id);
        let Ok(mut guard) = self.background.lock() else {
            return (Vec::new(), Vec::new());
        };
        loop {
            let running: Vec<String> = guard
                .running
                .iter()
                .filter(|(id, told)| **told == turns && wanted(id))
                .map(|(id, _)| id.clone())
                .collect();
            if is_cancelled() {
                return (Vec::new(), running);
            }
            let expired = deadline.is_some_and(|deadline| Instant::now() >= deadline);
            if running.is_empty() || expired {
                let mut finished = guard.finished.remove(&turns).unwrap_or_default();
                let kept: Vec<SubagentRunOutcome> = finished
                    .extract_if(.., |run| !wanted(&run.subagent_id))
                    .collect();
                if !kept.is_empty() {
                    guard.finished.insert(turns, kept);
                }
                return (finished, running);
            }
            let Ok((next, _)) = self
                .background_changed
                .wait_timeout(guard, WAIT_POLL_INTERVAL)
            else {
                return (Vec::new(), Vec::new());
            };
            guard = next;
        }
    }

    /// Returns results that `turns` took and could not use.
    pub(crate) fn put_back(&self, turns: TurnsOf, results: Vec<SubagentRunOutcome>) {
        if !results.is_empty()
            && let Ok(mut guard) = self.background.lock()
        {
            let finished = guard.finished.entry(turns).or_default();
            finished.splice(0..0, results);
        }
    }

    fn cancel_flag_of(&self, subagent_id: &str) -> bool {
        self.entries.lock().is_ok_and(|guard| {
            guard
                .get(subagent_id)
                .is_none_or(|entry| entry.cancel_flag.load(Ordering::SeqCst))
        })
    }

    fn set_awaiting_approval(&self, subagent_id: &str, awaiting: bool) {
        if let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(subagent_id)
        {
            entry.awaiting_approval = awaiting;
        }
    }

    fn has_inbox(&self, subagent_id: &str) -> bool {
        self.entries.lock().is_ok_and(|guard| {
            guard
                .get(subagent_id)
                .is_some_and(|entry| !entry.inbox.is_empty())
        })
    }

    fn take_inbox(&self, subagent_id: &str) -> Vec<String> {
        self.entries
            .lock()
            .ok()
            .and_then(|mut guard| {
                guard
                    .get_mut(subagent_id)
                    .map(|entry| std::mem::take(&mut entry.inbox))
            })
            .unwrap_or_default()
    }

    /// Delivers `message` to a running subagent, or continues a finished one in the background.
    /// Returns the id of the run that will act on it.
    pub fn send_message(
        self: &Arc<Self>,
        parent_session_id: &str,
        subagent_id: &str,
        message: &str,
        parent_permission_mode: AgentPermissionMode,
    ) -> Result<String, HarnessError> {
        let message = message.trim();
        if message.is_empty() {
            return Err(HarnessError::Agent("message must not be empty".into()));
        }
        let target = subagent_id.trim();
        let turns = self.turns_of(parent_session_id);
        let (spec, child_session_id) = {
            let mut guard = self
                .entries
                .lock()
                .map_err(|_| HarnessError::Runtime("subagent registry mutex poisoned".into()))?;
            let entry = guard
                .get_mut(target)
                .filter(|entry| entry.owner == turns.owner)
                .ok_or_else(|| HarnessError::Agent(format!("unknown subagent `{target}`")))?;
            if entry.is_active() {
                turns.may_reach(target, entry)?;
                entry.inbox.push(message.to_owned());
                return Ok(target.to_owned());
            }
            (entry.spec.clone(), entry.record.child_session_id.clone())
        };
        let transcript = self
            .sessions
            .get(AgentSessionGetRequest {
                session_id: child_session_id,
            })
            .map(|session| session.messages)
            .unwrap_or_default();
        let request = SubagentSpawnRequest {
            background: true,
            tasks: vec![SubagentTaskSpec {
                prompt: message.to_owned(),
                ..spec
            }],
            ..Default::default()
        };
        let ids = self.spawn_background(
            parent_session_id,
            None,
            parent_permission_mode,
            request,
            &transcript,
        )?;
        Ok(ids.into_iter().next().unwrap_or_default())
    }

    /// Starts every requested subagent on its own thread and returns their ids.
    pub fn spawn_background(
        self: &Arc<Self>,
        parent_session_id: &str,
        parent_call_id: Option<&str>,
        parent_permission_mode: AgentPermissionMode,
        request: SubagentSpawnRequest,
        prior_messages: &[AgentMessage],
    ) -> Result<Vec<String>, HarnessError> {
        let plan =
            Arc::new(self.plan_spawn(parent_session_id, parent_permission_mode, &request)?);
        let turns = self.turns_of(parent_session_id);
        let is_parallel = plan.task_specs.len() > 1;
        let ids: Vec<String> = plan
            .task_specs
            .iter()
            .map(|_| self.next_subagent_id(parent_session_id))
            .collect();
        {
            let mut guard = self
                .background
                .lock()
                .map_err(|_| HarnessError::Runtime("background subagent lock poisoned".into()))?;
            let running = guard.running.values();
            let active: Vec<_> = running.filter(|told| told.owner == turns.owner).collect();
            let of_others = active.iter().filter(|told| **told != &turns).count();
            let active = active.len();
            if active + ids.len() > MAX_PARALLEL_SUBAGENTS {
                ids.iter().for_each(|id| self.forget_turn(id));
                let others = match of_others {
                    0 => String::new(),
                    n => format!(", {n} of them started by others in this conversation"),
                };
                return Err(HarnessError::Agent(format!(
                    "at most {MAX_PARALLEL_SUBAGENTS} background subagents may run at once ({active} running{others})"
                )));
            }
            for id in &ids {
                guard.running.insert(id.clone(), turns.clone());
            }
        }
        for (index, id) in ids.iter().enumerate() {
            let manager = Arc::clone(self);
            let plan = Arc::clone(&plan);
            let id = id.clone();
            let parent_session_id = parent_session_id.to_owned();
            let parent_call_id = parent_call_id.map(str::to_owned);
            let prior_messages = prior_messages.to_vec();
            std::thread::spawn(move || {
                let spec = &plan.task_specs[index];
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    manager.run_single_child(
                        &id,
                        &parent_session_id,
                        None,
                        parent_call_id.as_deref(),
                        &plan,
                        &prior_messages,
                        is_parallel,
                        spec,
                    )
                }))
                .unwrap_or_else(|_| {
                    Err(HarnessError::Runtime(
                        "subagent worker thread panicked".into(),
                    ))
                });
                let outcome = result.unwrap_or_else(|err| {
                    failed_outcome(id.clone(), spec, &plan.budget, &err.to_string())
                });
                let is_stopped = manager.is_stopped(&id);
                if let Ok(mut guard) = manager.background.lock()
                    && let Some(told) = guard.running.remove(&id)
                    && !is_stopped
                {
                    guard.finished.entry(told).or_default().push(outcome);
                }
                manager.background_changed.notify_all();
            });
        }
        Ok(ids)
    }

    fn next_subagent_id(&self, parent_session_id: &str) -> String {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("sub-{seq}-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let child = child_session_id(&id);
        if let Some(hook) = &self.tool_hook {
            hook.on_spawn(&child, parent_session_id);
        }
        self.note_limits_of_child(parent_session_id, &child);
        id
    }

    fn forget_turn(&self, subagent_id: &str) {
        let child = child_session_id(subagent_id);
        if let Some(hook) = &self.tool_hook {
            hook.on_end(&child);
        }
        if let Some(modes) = &self.permission_modes {
            modes.forget_subagent(&child);
        }
        if let Ok(mut children) = self.unattended_children.lock() {
            children.remove(&child);
        }
    }

    /// Set once the subagent of `child_session_id` was stopped.
    pub(crate) fn cancel_flag(&self, child_session_id: &str) -> Option<Arc<AtomicBool>> {
        let id = child_session_id.strip_prefix(CHILD_SESSION_PREFIX)?;
        let guard = self.entries.lock().ok()?;
        Some(Arc::clone(&guard.get(id)?.cancel_flag))
    }

    /// Those that the turn at work in `parent_session_id` hears of.
    pub fn list_for_parent(&self, parent_session_id: &str) -> Vec<SubagentRecord> {
        let turns = self.turns_of(parent_session_id);
        let Ok(guard) = self.entries.lock() else {
            return Vec::new();
        };
        guard
            .values()
            .filter(|entry| turns.hear_of(entry))
            .map(|entry| entry.record.clone())
            .collect()
    }

    pub fn live_nodes(&self, parent_session_id: &str) -> Vec<SubagentNode> {
        let owner = self.owner_of(parent_session_id);
        let Ok(guard) = self.entries.lock() else {
            return Vec::new();
        };
        guard
            .values()
            .filter(|entry| entry.owner == owner)
            .map(|entry| SubagentNode {
                subagent_id: entry.record.subagent_id.clone(),
                child_session_id: Some(entry.record.child_session_id.clone()),
                parent_event_id: entry.parent_event_id.clone(),
                status: entry.record.status.clone(),
                summary: entry.record.summary.clone(),
                event_count: entry.event_count.max(1),
            })
            .collect()
    }

    pub fn inspect_subagent_worktree_diff(
        &self,
        subagent_id: &str,
    ) -> Result<SubagentWorktreeDiff, HarnessError> {
        let preserved = self
            .preserved_worktrees
            .lock()
            .ok()
            .and_then(|guard| guard.get(subagent_id.trim()).cloned())
            .ok_or_else(|| {
                HarnessError::Agent(format!(
                    "no preserved worktree found for subagent `{}`",
                    subagent_id.trim()
                ))
            })?;
        let sandbox = WorkspaceSandbox::new(&preserved.worktree_path)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let status = git_status(&sandbox).map_err(|err| HarnessError::Agent(err.to_string()))?;
        let (staged, diff_text, truncated) = if let Some(base) = preserved.base_commit.as_deref() {
            let mut staged_set: BTreeSet<String> = status.staged.into_iter().collect();
            for p in git_changed_files_against(&preserved.worktree_path, &format!("{base}..HEAD")) {
                staged_set.insert(p);
            }
            let (raw_diff, truncated) =
                git_diff_against_bounded(&preserved.worktree_path, base, 256 * 1024);
            (staged_set.into_iter().collect(), raw_diff, truncated)
        } else {
            let diff = git_diff_bounded(&sandbox, 256 * 1024)
                .map_err(|err| HarnessError::Agent(err.to_string()))?;
            (status.staged, diff.raw_diff, diff.truncated)
        };
        Ok(SubagentWorktreeDiff {
            subagent_id: subagent_id.trim().to_owned(),
            worktree_path: preserved.worktree_path.display().to_string(),
            staged,
            unstaged: status.unstaged,
            untracked: status.untracked,
            diff: diff_text,
            truncated,
        })
    }

    pub fn merge_subagent_worktree(
        &self,
        subagent_id: &str,
        cleanup_after_merge: bool,
        checkpoints: &WorkspaceCheckpointStore,
    ) -> Result<SubagentWorktreeMergeResult, HarnessError> {
        let target_id = subagent_id.trim();
        let preserved = self
            .preserved_worktrees
            .lock()
            .ok()
            .and_then(|guard| guard.get(target_id).cloned())
            .ok_or_else(|| {
                HarnessError::Agent(format!(
                    "no preserved worktree found for subagent `{target_id}`"
                ))
            })?;
        let parent_sandbox = self
            .resolve_parent_workspace_sandbox(&preserved.parent_session_id)
            .ok_or_else(|| {
                HarnessError::Agent(
                    "parent workspace root is unavailable for worktree merge".into(),
                )
            })?;
        let child_sandbox = WorkspaceSandbox::new(&preserved.worktree_path)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;

        let applied_files = {
            let _lock = self
                .worktree_git_lock
                .lock()
                .map_err(|_| HarnessError::Runtime("worktree git lock poisoned".into()))?;
            let status =
                git_status(&child_sandbox).map_err(|err| HarnessError::Agent(err.to_string()))?;
            let derived_base;
            let base_ref = match preserved.base_commit.as_deref() {
                Some(base) if !base.trim().is_empty() => base,
                _ => {
                    derived_base = derive_worktree_merge_base(
                        parent_sandbox.root(),
                        &preserved.worktree_path,
                    )?;
                    &derived_base
                }
            };
            let changed_tracked = git_changed_files_against(&preserved.worktree_path, base_ref);
            let mut applied = BTreeSet::new();

            let diff_bytes = if !changed_tracked.is_empty()
                || !status.staged.is_empty()
                || !status.unstaged.is_empty()
            {
                let diff_out = std::process::Command::new("git")
                    .args(["diff", "--binary", base_ref])
                    .current_dir(&preserved.worktree_path)
                    .output()
                    .map_err(HarnessError::Io)?;
                if !diff_out.status.success() {
                    return Err(HarnessError::Agent(format!(
                        "git diff in worktree failed: {}",
                        String::from_utf8_lossy(&diff_out.stderr).trim()
                    )));
                }
                diff_out.stdout
            } else {
                Vec::new()
            };

            // Conflict pre-check 1: never silently overwrite an existing parent file with a
            // conflicting untracked file from the subagent worktree. Walk directories if any.
            let mut untracked_files = Vec::new();
            collect_untracked_files_recursive(
                &child_sandbox,
                &status.untracked,
                &mut untracked_files,
            )?;
            let mut untracked_payloads: Vec<(String, Vec<u8>, bool)> = Vec::new();
            for rel in untracked_files {
                let src = child_sandbox
                    .resolve_existing(&rel)
                    .map_err(|err| HarnessError::Agent(err.to_string()))?;
                if src.is_file() {
                    let bytes = std::fs::read(&src)?;
                    let parent_target = parent_sandbox.root().join(&rel);
                    let mut already_identical = false;
                    if parent_target.exists() {
                        if !parent_target.is_file() {
                            return Err(HarnessError::Agent(format!(
                                "worktree merge conflict: parent path `{rel}` exists and is not a regular file"
                            )));
                        }
                        let existing = std::fs::read(&parent_target)?;
                        if existing != bytes {
                            return Err(HarnessError::Agent(format!(
                                "worktree merge conflict: parent workspace already has differing `{rel}`"
                            )));
                        }
                        already_identical = true;
                    }
                    untracked_payloads.push((rel, bytes, already_identical));
                }
            }

            // Conflict pre-check 2: exact `git apply --check`, with 3-way merge fallback if
            // parent edited a different region of the same file cleanly.
            let tracked = changed_tracked
                .iter()
                .chain(&status.staged)
                .chain(&status.unstaged);
            let new = untracked_payloads.iter().map(|(rel, ..)| rel);
            let changed: Vec<&str> = tracked.clone().chain(new).map(String::as_str).collect();
            checkpoints.watch_user(&parent_sandbox, &changed, || {
                if !diff_bytes.is_empty() {
                    let root = parent_sandbox.root();
                    if run_git_apply(root, &diff_bytes, true).is_ok() {
                        run_git_apply(root, &diff_bytes, false)?;
                    } else {
                        run_git_apply_3way_safe(root, &diff_bytes, &changed_tracked)?;
                    }
                    applied.extend(tracked.cloned());
                }
                for (rel, bytes, already_identical) in &untracked_payloads {
                    if *already_identical {
                        applied.insert(rel.clone());
                    } else {
                        let written = parent_sandbox
                            .write_atomic(rel, bytes)
                            .map_err(|err| HarnessError::Agent(err.to_string()))?;
                        applied.insert(written.path);
                    }
                }
                Ok::<_, HarnessError>(())
            })?;

            applied.into_iter().collect::<Vec<_>>()
        };

        let cleaned_up = if cleanup_after_merge {
            self.cleanup_subagent_worktree(target_id)?
        } else {
            false
        };

        Ok(SubagentWorktreeMergeResult {
            subagent_id: target_id.to_owned(),
            worktree_path: preserved.worktree_path.display().to_string(),
            applied_files,
            cleaned_up,
        })
    }

    pub fn cleanup_subagent_worktree(&self, subagent_id: &str) -> Result<bool, HarnessError> {
        let target_id = subagent_id.trim();
        let preserved = self
            .preserved_worktrees
            .lock()
            .ok()
            .and_then(|guard| guard.get(target_id).cloned());
        let Some(entry) = preserved else {
            return Ok(false);
        };
        let parent_sandbox = self
            .resolve_parent_workspace_sandbox(&entry.parent_session_id)
            .ok_or_else(|| {
                HarnessError::Agent(
                    "parent workspace root is unavailable for worktree cleanup".into(),
                )
            })?;
        {
            let _lock = self
                .worktree_git_lock
                .lock()
                .map_err(|_| HarnessError::Runtime("worktree git lock poisoned".into()))?;
            git_worktree_remove(&parent_sandbox, &entry.worktree_path, true)
                .map_err(|err| HarnessError::Agent(err.to_string()))?;
        }
        if let Ok(mut guard) = self.preserved_worktrees.lock() {
            guard.remove(target_id);
        }
        if let Some(home) = self.lilia_home() {
            let snapshot = self
                .preserved_worktrees
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_default();
            save_worktree_index(home, &snapshot)?;
        }
        Ok(true)
    }

    /// Merges durable `SubagentNode`s projected from `SessionStore` events with live in-flight
    /// subagents tracked by this manager (so UI sees live running/queued/cancelled children even
    /// while the parent turn is still in flight).
    pub fn merge_live_nodes(
        &self,
        parent_session_id: &str,
        mut persisted: Vec<SubagentNode>,
    ) -> Vec<SubagentNode> {
        let owner = self.owner_of(parent_session_id);
        let Ok(guard) = self.entries.lock() else {
            return persisted;
        };
        let mut index_by_id: BTreeMap<String, usize> = persisted
            .iter()
            .enumerate()
            .map(|(i, n)| (n.subagent_id.clone(), i))
            .collect();
        for entry in guard.values() {
            if entry.owner != owner {
                continue;
            }
            if let Some(&idx) = index_by_id.get(&entry.record.subagent_id) {
                let node = &mut persisted[idx];
                if node.child_session_id.is_none() {
                    node.child_session_id = Some(entry.record.child_session_id.clone());
                }
                node.status = entry.record.status.clone();
                if !entry.record.summary.trim().is_empty() {
                    node.summary = entry.record.summary.clone();
                }
                node.event_count = node.event_count.max(entry.event_count);
            } else {
                let idx = persisted.len();
                index_by_id.insert(entry.record.subagent_id.clone(), idx);
                persisted.push(SubagentNode {
                    subagent_id: entry.record.subagent_id.clone(),
                    child_session_id: Some(entry.record.child_session_id.clone()),
                    parent_event_id: entry.parent_event_id.clone(),
                    status: entry.record.status.clone(),
                    summary: entry.record.summary.clone(),
                    event_count: entry.event_count.max(1),
                });
            }
        }
        persisted
    }

    /// Reads the durable child session transcript for `subagent_id`.
    pub fn transcript(
        &self,
        subagent_id: &str,
    ) -> Result<Vec<SubagentTranscriptEntry>, HarnessError> {
        let child_session_id = self
            .entries
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .get(subagent_id)
                    .map(|e| e.record.child_session_id.clone())
            })
            .unwrap_or_else(|| format!("sess-subagent-{subagent_id}"));
        let session = self
            .sessions
            .get(AgentSessionGetRequest {
                session_id: child_session_id,
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let entries = session
            .messages
            .into_iter()
            .filter_map(|msg| {
                let content = msg.content.trim().to_owned();
                if content.is_empty() {
                    return None;
                }
                let role = match msg.role {
                    AgentRole::User => "user",
                    AgentRole::Assistant => "assistant",
                    AgentRole::Tool => "tool",
                    AgentRole::System => "system",
                }
                .to_owned();
                Some(SubagentTranscriptEntry {
                    role,
                    content,
                    tool_name: msg.name,
                })
            })
            .collect();
        Ok(entries)
    }

    /// Marks the turn of `session_id` as running. There is at most one at a time.
    pub(crate) fn turn_runs(&self, session_id: &str) -> RunningTurnGuard<'_> {
        if let Ok(mut statuses) = self.parent_statuses.lock() {
            statuses.running_turns.insert(session_id.to_owned());
        }
        RunningTurnGuard {
            manager: self,
            session_id: session_id.to_owned(),
        }
    }

    /// Writes the waiting `SubAgentStatus` updates of `parent_session_id`. Only for the thread that
    /// runs its turns, while the agent itself does not run.
    pub(crate) fn flush_pending_parent_events(&self, parent_session_id: &str) {
        if let Ok(mut statuses) = self.parent_statuses.lock() {
            self.write_pending_statuses(&mut statuses, parent_session_id);
        }
    }

    fn write_pending_statuses(&self, statuses: &mut ParentStatuses, parent_session_id: &str) {
        if let Some(pending) = statuses.pending.remove(parent_session_id) {
            self.append_parent_statuses_now(parent_session_id, pending);
        }
    }

    /// Aborts a running subagent by ID, immediately waking its in-flight model call, cancelling
    /// any active tool `TaskHandle` and child terminal process trees, and recording `Cancelled`.
    pub fn abort_subagent(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
    ) -> Result<bool, HarnessError> {
        let owner = self.owner_of(parent_session_id);
        let stopped =
            self.mark_stopped(|id, entry| id == subagent_id.trim() && entry.owner == owner)?;
        self.cancel_stopped(&stopped);
        self.end_stopped(parent_session_id, &stopped);
        Ok(!stopped.is_empty())
    }

    /// Like [`Self::abort_subagent`], on behalf of the turn at work in `parent_session_id`.
    fn cancel_by_turn(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
    ) -> Result<bool, HarnessError> {
        let turns = self.turns_of(parent_session_id);
        if let Ok(entries) = self.entries.lock()
            && let Some(entry) = entries.get(subagent_id)
            && entry.owner == turns.owner
        {
            turns.may_reach(subagent_id, entry)?;
        }
        self.abort_subagent(parent_session_id, subagent_id)
    }

    /// Aborts the active subagents belonging to `parent_session_id` and returns how many.
    pub(crate) fn abort_for_parent(
        &self,
        parent_session_id: &str,
        by: StartedBy,
    ) -> Result<usize, HarnessError> {
        let stopped = self.stop_calls_for_parent(parent_session_id, by)?;
        self.cancel_stopped(&stopped);
        self.end_stopped(parent_session_id, &stopped);
        Ok(stopped.len())
    }

    /// No call of the subagents starts from now on. [`Self::cancel_stopped`] and then
    /// [`Self::end_stopped`] end what they are doing.
    pub(crate) fn stop_calls_for_parent(
        &self,
        parent_session_id: &str,
        by: StartedBy,
    ) -> Result<Vec<StoppedSubagent>, HarnessError> {
        let turns = self.turns_of(parent_session_id);
        self.mark_stopped(|_, entry| match by {
            StartedBy::Anyone => entry.owner == turns.owner,
            StartedBy::Runs => entry.owner == turns.owner && entry.automation.is_some(),
            StartedBy::ThisTurn => turns.hear_of(entry),
        })
    }

    fn mark_stopped(
        &self,
        is_meant: impl Fn(&str, &ActiveSubagentEntry) -> bool,
    ) -> Result<Vec<StoppedSubagent>, HarnessError> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| HarnessError::Runtime("subagent registry mutex poisoned".into()))?;
        let mut stopped = Vec::new();
        for (id, entry) in guard.iter_mut() {
            if !entry.is_active() || !is_meant(id, entry) {
                continue;
            }
            entry.cancel_flag.store(true, Ordering::SeqCst);
            stopped.push(StoppedSubagent {
                subagent_id: id.clone(),
                child_session_id: entry.record.child_session_id.clone(),
            });
        }
        Ok(stopped)
    }

    /// A turn that waits for the subagents goes on after this.
    pub(crate) fn cancel_stopped(&self, stopped: &[StoppedSubagent]) {
        let mut tools = Vec::new();
        if let Ok(mut guard) = self.entries.lock() {
            for subagent in stopped {
                let Some(entry) = guard.get_mut(&subagent.subagent_id) else {
                    continue;
                };
                entry.record.status = SubAgentRunStatus::Cancelled;
                entry.record.summary = "Cancelled by request".into();
                entry.event_count += 1;
                entry.cancel_notify.notify_waiters();
                tools.extend(entry.active_tool_handle.clone());
            }
        }
        for tool in &tools {
            let _ = self.client.cancel_task(tool);
        }
    }

    pub(crate) fn end_stopped(&self, parent_session_id: &str, stopped: &[StoppedSubagent]) {
        for subagent in stopped {
            let _ = self
                .terminal_execution_tracker
                .cancel_session(&subagent.child_session_id);
        }
        for subagent in stopped {
            self.record_parent_status(
                parent_session_id,
                None,
                None,
                &subagent.subagent_id,
                SubAgentRunStatus::Cancelled,
                "Cancelled by request",
            );
        }
    }

    fn plan_spawn(
        &self,
        parent_session_id: &str,
        parent_permission_mode: AgentPermissionMode,
        request: &SubagentSpawnRequest,
    ) -> Result<SpawnPlan, HarnessError> {
        if parent_session_id.starts_with(CHILD_SESSION_PREFIX) {
            return Err(HarnessError::Agent(
                "nested subagent spawning from inside a child subagent is forbidden".into(),
            ));
        }

        let parent_session = self
            .sessions
            .get(AgentSessionGetRequest {
                session_id: parent_session_id.to_owned(),
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;

        let parent_profile = self
            .agent_loop
            .profile(&parent_session.profile_id)
            .map_err(|err| HarnessError::Agent(err.to_string()))?
            .ok_or_else(|| {
                HarnessError::Profile(format!(
                    "parent session profile `{}` is not configured",
                    parent_session.profile_id
                ))
            })?;

        let parent_conversation_id_for_plan = resolve_conversation_id_for_session(
            self.product_store.as_deref(),
            Some(&self.parent_sessions),
            parent_session_id,
        );
        let parent_plan_mode = parent_session.profile_id.ends_with(PLAN_PROFILE_SUFFIX)
            || parent_permission_mode == AgentPermissionMode::ReadOnly
            || parent_conversation_id_for_plan.as_ref().is_some_and(|tid| {
                self.prompt_resolver
                    .as_ref()
                    .is_some_and(|resolver| resolver.is_plan_mode_enabled(tid))
            });

        let task_specs = normalize_spawn_tasks(request)?;
        if task_specs.len() > MAX_PARALLEL_SUBAGENTS {
            return Err(HarnessError::Agent(format!(
                "subagent batch size {} exceeds maximum {}",
                task_specs.len(),
                MAX_PARALLEL_SUBAGENTS
            )));
        }

        let parent_budget = DelegationBudget {
            max_context_tokens: Some(200_000),
            max_total_tokens: Some(MAX_SUBAGENT_TOTAL_TOKENS),
            max_cost_microunits: None,
            deadline_unix_ms: None,
            max_child_steps: Some(MAX_SUBAGENT_STEPS),
        };
        let parent_tools = collect_profile_tools(&parent_profile);
        let parent_permissions = if parent_plan_mode {
            vec!["read".to_owned()]
        } else {
            vec!["read".to_owned(), "write".to_owned()]
        };
        let parent_scope = DelegationScope {
            allowed_tools: parent_tools,
            allowed_permissions: parent_permissions,
            inherit_conversation: true,
            inherit_knowledge: true,
        };

        let inherited_summary = if task_specs.iter().any(|t| t.inherit_conversation) {
            Some(summarize_parent_messages(&parent_session.messages))
        } else {
            None
        };

        Ok(SpawnPlan {
            profile: parent_profile,
            plan_mode: parent_plan_mode,
            permission_mode: parent_permission_mode,
            budget: parent_budget,
            scope: parent_scope,
            inherited_summary,
            task_specs,
        })
    }

    /// Executes one or more isolated child subagent sessions (`AgentAsTool` or `Parallel`)
    /// under intersected [`DelegationBudget`] and [`DelegationScope`].
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_for_session(
        &self,
        parent_session_id: &str,
        parent_turn_id: Option<&str>,
        parent_call_id: Option<&str>,
        parent_permission_mode: AgentPermissionMode,
        request: SubagentSpawnRequest,
    ) -> Result<SubagentExecutionResult, HarnessError> {
        let plan = self.plan_spawn(parent_session_id, parent_permission_mode, &request)?;
        let task_specs = &plan.task_specs;
        let effective_mode = if task_specs.len() > 1 {
            SubagentExecutionMode::Parallel
        } else {
            request.mode
        };

        if effective_mode == SubagentExecutionMode::Parallel && task_specs.len() > 1 {
            let results: Vec<Result<SubagentRunOutcome, HarnessError>> = std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(task_specs.len());
                for spec in task_specs {
                    let plan = &plan;
                    handles.push(s.spawn(move || {
                        self.run_single_child(
                            &self.next_subagent_id(parent_session_id),
                            parent_session_id,
                            parent_turn_id,
                            parent_call_id,
                            plan,
                            &[],
                            true,
                            spec,
                        )
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(HarnessError::Runtime(
                                "subagent worker thread panicked".into(),
                            ))
                        })
                    })
                    .collect()
            });
            let mut runs = Vec::with_capacity(results.len());
            let mut first_err: Option<HarnessError> = None;
            let mut any_ok = false;
            for (idx, item) in results.into_iter().enumerate() {
                match item {
                    Ok(run) => {
                        any_ok = true;
                        runs.push(run);
                    }
                    Err(err) => {
                        runs.push(failed_outcome(
                            format!("sub-failed-{}", idx + 1),
                            &task_specs[idx],
                            &plan.budget,
                            &err.to_string(),
                        ));
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
            }
            if !any_ok && let Some(err) = first_err {
                return Err(err);
            }
            Ok(SubagentExecutionResult {
                mode: SubagentExecutionMode::Parallel,
                runs,
            })
        } else {
            let is_parallel = effective_mode == SubagentExecutionMode::Parallel;
            let mut runs = Vec::with_capacity(task_specs.len());
            for spec in task_specs {
                runs.push(self.run_single_child(
                    &self.next_subagent_id(parent_session_id),
                    parent_session_id,
                    parent_turn_id,
                    parent_call_id,
                    &plan,
                    &[],
                    is_parallel,
                    spec,
                )?);
            }
            Ok(SubagentExecutionResult {
                mode: effective_mode,
                runs,
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_single_child(
        &self,
        subagent_id: &str,
        parent_session_id: &str,
        parent_turn_id: Option<&str>,
        parent_call_id: Option<&str>,
        plan: &SpawnPlan,
        prior_messages: &[AgentMessage],
        is_parallel: bool,
        spec: &SubagentTaskSpec,
    ) -> Result<SubagentRunOutcome, HarnessError> {
        let _end = SubagentEnd {
            manager: self,
            subagent_id,
        };
        let subagent_id = subagent_id.to_owned();
        let SpawnPlan {
            profile: parent_profile,
            budget: parent_budget,
            scope: parent_scope,
            ..
        } = plan;
        let parent_plan_mode = plan.plan_mode;
        let parent_permission_mode = plan.permission_mode;
        let inherited_summary = plan.inherited_summary.as_deref();
        let child_session_id = child_session_id(&subagent_id);
        let role = spec
            .role
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .unwrap_or(DEFAULT_ROLE)
            .to_owned();
        let custom_agent = self
            .discover_custom_agents(parent_session_id)
            .into_iter()
            .find(|def| def.name.eq_ignore_ascii_case(&role));

        let requested_tools = if !spec.allowed_tools.is_empty() {
            spec.allowed_tools.clone()
        } else if let Some(def) = &custom_agent
            && !def.allowed_tools.is_empty()
        {
            def.allowed_tools.clone()
        } else {
            parent_scope.allowed_tools.clone()
        };
        let custom_read_only = custom_agent.as_ref().is_some_and(|def| {
            def.permission_mode.as_deref().is_some_and(|mode| {
                matches!(
                    mode.trim().to_ascii_lowercase().as_str(),
                    "plan" | "readonly" | "read_only" | "read-only" | "dontask"
                )
            })
        });
        let requested_permissions = if spec.read_only || parent_plan_mode || custom_read_only {
            vec!["read".to_owned()]
        } else {
            vec!["read".to_owned(), "write".to_owned()]
        };
        let child_budget = DelegationBudget {
            max_context_tokens: None,
            max_total_tokens: spec.max_total_tokens,
            max_cost_microunits: None,
            deadline_unix_ms: None,
            max_child_steps: Some(
                spec.max_steps
                    .or_else(|| custom_agent.as_ref().and_then(|d| d.max_steps))
                    .unwrap_or(DEFAULT_SUBAGENT_MAX_STEPS),
            ),
        };
        let requested_scope = DelegationScope {
            allowed_tools: requested_tools,
            allowed_permissions: requested_permissions,
            inherit_conversation: spec.inherit_conversation,
            inherit_knowledge: true,
        };

        let (effective_budget, mut effective_scope) = intersect_delegation_policy(
            parent_budget,
            &child_budget,
            parent_scope,
            &requested_scope,
        );
        // A subagent spawns no subagents. The lists and tasks belong to its parent, and so does
        // what the design principles say.
        effective_scope.allowed_tools.retain(|tool| {
            !tool.starts_with("subagent.")
                && !tool.starts_with("task.")
                && !TASK_WRITE_TOOLS.contains(&tool.as_str())
                && tool != crate::todo::TODO_WRITE_TOOL_NAME
        });

        let child_profile = derive_child_profile(parent_profile, &subagent_id, &effective_scope);
        let _profile_cleanup =
            ChildToolProfileCleanupGuard::new(self.tools.clone(), child_profile.clone());
        self.tools.configure_profile(&child_profile);

        let _ = self
            .sessions
            .create(AgentSessionCreateRequest {
                session_id: Some(child_session_id.clone()),
                profile_id: child_profile.profile_id.clone(),
                title: Some(session_title(&role)),
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;

        if let Ok(mut map) = self.parent_sessions.write() {
            map.insert(child_session_id.clone(), parent_session_id.to_owned());
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        // The turn may have ended since it started one in the background.
        let told = self.background.lock().ok();
        let told = told.and_then(|runs| runs.running.get(&subagent_id).cloned());
        let TurnsOf { owner, automation } =
            told.unwrap_or_else(|| self.turns_of_child(parent_session_id, &child_session_id));
        if let Ok(mut guard) = self.entries.lock() {
            guard.insert(
                subagent_id.clone(),
                ActiveSubagentEntry {
                    record: SubagentRecord {
                        subagent_id: subagent_id.clone(),
                        parent_session_id: parent_session_id.to_owned(),
                        child_session_id: child_session_id.clone(),
                        role: role.clone(),
                        status: SubAgentRunStatus::Queued,
                        summary: format!("Queued {role} subagent"),
                    },
                    parent_event_id: parent_call_id.map(str::to_owned),
                    event_count: 1,
                    cancel_flag: Arc::clone(&cancel_flag),
                    cancel_notify: Arc::clone(&cancel_notify),
                    active_tool_handle: None,
                    owner,
                    automation,
                    spec: spec.clone(),
                    awaiting_approval: false,
                    inbox: Vec::new(),
                },
            );
        }

        self.record_parent_status(
            parent_session_id,
            parent_turn_id,
            parent_call_id,
            &subagent_id,
            SubAgentRunStatus::Queued,
            &format!("Queued {role} subagent"),
        );

        let workspace_summary = self
            .resolve_parent_workspace_sandbox(parent_session_id)
            .map(|sandbox| summarize_workspace_context(&sandbox));

        let mut prompt_sections = Vec::new();
        let mut role_instructions = Vec::new();
        let baseline = lilia_contracts::harness_subagent_baseline().trim();
        if !baseline.is_empty() {
            role_instructions.push(baseline.to_owned());
        }
        if let Some(custom_prompt) = custom_agent
            .as_ref()
            .map(|d| d.system_prompt.trim())
            .filter(|s| !s.is_empty())
        {
            role_instructions.push(format!("Custom role (`{role}`):\n{custom_prompt}"));
        } else if let Some(builtin_role) = lilia_contracts::harness_subagent_role_prompt(&role) {
            role_instructions.push(builtin_role.trim().to_owned());
        } else {
            role_instructions.push(format!(
                "Role: {role}. Focus strictly on the assigned subtask."
            ));
        }
        prompt_sections.push(format!(
            "<subagent-instructions>\n{}\n</subagent-instructions>",
            role_instructions.join("\n\n")
        ));
        if let Some(ws_summary) = workspace_summary
            && !ws_summary.is_empty()
        {
            prompt_sections.push(format!("Parent workspace summary:\n{ws_summary}"));
        }
        if spec.inherit_conversation
            && let Some(summary) = inherited_summary
            && !summary.is_empty()
        {
            prompt_sections.push(format!("Parent context summary:\n{summary}"));
        }
        let mut child_prompt = format!(
            "{}\n\nAssigned subtask:\n{}",
            prompt_sections.join("\n\n"),
            spec.prompt
        );

        let write_permitted = !spec.read_only
            && !parent_plan_mode
            && effective_scope
                .allowed_permissions
                .iter()
                .any(|p| p == "write" || p == "*");
        let child_permission_mode = if !write_permitted {
            AgentPermissionMode::ReadOnly
        } else {
            parent_permission_mode
        };

        let parent_conversation_id = resolve_conversation_id_for_session(
            self.product_store.as_deref(),
            Some(&self.parent_sessions),
            parent_session_id,
        );
        let parent_reasoning_effort = parent_conversation_id
            .as_ref()
            .and_then(|tid| {
                Some(
                    self.conversation_overrides
                        .as_ref()?
                        .reasoning_effort(tid.as_str()),
                )
            })
            .unwrap_or(ReasoningEffort::Auto);
        let custom_model = custom_agent
            .as_ref()
            .and_then(|def| def.model.as_deref())
            .map(str::trim)
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("inherit"));
        let (provider_hint, model_name, mut child_system_instructions) = if let Some(resolver) =
            self.prompt_resolver.as_ref()
        {
            let target = resolver.resolve_prompt_target(
                &parent_profile.profile_id,
                parent_conversation_id.as_ref(),
                None,
                custom_model,
            );
            let instructions = resolver.static_system_instructions_for_target(&target);
            (target.provider_id, target.model_id, instructions)
        } else {
            let default_provider = self.model.default_provider();
            let provider_hint = (!default_provider.trim().is_empty()).then_some(default_provider);
            let model_name = custom_model
                .map(str::to_owned)
                .or_else(|| {
                    provider_hint.as_deref().and_then(|pid| {
                        self.provider_models
                            .lock()
                            .ok()
                            .and_then(|guard| guard.get(pid).cloned())
                    })
                })
                .or_else(|| {
                    child_profile
                        .adapters
                        .first()
                        .map(|adapter| adapter.model.clone())
                })
                .unwrap_or_else(|| "deepseek-chat".to_owned());
            (
                provider_hint,
                model_name,
                child_profile.system_instructions.clone(),
            )
        };

        let max_steps = effective_budget
            .max_child_steps
            .unwrap_or(DEFAULT_SUBAGENT_MAX_STEPS)
            .clamp(1, MAX_SUBAGENT_STEPS);

        if let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(&subagent_id)
            && !cancel_flag.load(Ordering::SeqCst)
        {
            entry.record.status = SubAgentRunStatus::Running;
            entry.record.summary = format!("Running {role} subagent");
            entry.event_count += 1;
        }
        if !cancel_flag.load(Ordering::SeqCst) {
            self.record_parent_status(
                parent_session_id,
                parent_turn_id,
                parent_call_id,
                &subagent_id,
                SubAgentRunStatus::Running,
                &format!("Running {role} subagent"),
            );
        }

        let want_worktree =
            (is_parallel && !spec.read_only && !parent_plan_mode && write_permitted)
                || spec.isolate_worktree;
        let mut worktree_guard: Option<WorktreeIsolationGuard> = None;
        if want_worktree
            && let Some(parent_sandbox) = self.resolve_parent_workspace_sandbox(parent_session_id)
            && git_status(&parent_sandbox)
                .map(|st| st.is_git_repo)
                .unwrap_or(false)
        {
            let worktrees_root = self
                .lilia_home()
                .as_ref()
                .map(|home| home.join("worktrees"))
                .unwrap_or_else(|| std::env::temp_dir().join("lilia-worktrees"));
            std::fs::create_dir_all(&worktrees_root)?;
            let wt_target = worktrees_root.join(&subagent_id);
            let created = {
                let _git_guard = self.worktree_git_lock.lock().map_err(|_| {
                    HarnessError::Runtime("subagent worktree git mutex poisoned".into())
                })?;
                git_worktree_add(&parent_sandbox, &wt_target, None).map_err(|err| {
                    HarnessError::Agent(format!(
                        "failed creating isolated git worktree for subagent `{subagent_id}`: {err}"
                    ))
                })?
            };
            self.session_workspace_overrides
                .register(child_session_id.clone(), created.path.clone());
            worktree_guard = Some(WorktreeIsolationGuard {
                parent_sandbox,
                worktree_path: created.path,
                base_commit: created.head_commit,
                child_session_id: child_session_id.clone(),
                overrides: self.session_workspace_overrides.clone(),
                git_lock: Arc::clone(&self.worktree_git_lock),
                preserve: false,
            });
        }
        let isolated_worktree = worktree_guard.is_some();

        let hook_engine_opt = match self.extensions.as_ref() {
            Some(sources) => {
                let ws = self
                    .resolve_parent_workspace_sandbox(parent_session_id)
                    .map(|s| s.root().to_path_buf());
                match sources.hook_engine(ws, Some(parent_session_id)) {
                    Ok(engine) => Some(engine),
                    Err(err) => {
                        if let Some(mut guard) = worktree_guard.take() {
                            guard.cleanup_now();
                        }
                        let reason = format!("failed loading hooks for SubagentStart: {err}");
                        self.fail_subagent_start(
                            &subagent_id,
                            parent_session_id,
                            parent_turn_id,
                            parent_call_id,
                            &reason,
                        );
                        return Err(HarnessError::Agent(reason));
                    }
                }
            }
            None => None,
        };
        if let Some(ref hook_engine) = hook_engine_opt {
            let outcome = match hook_engine.run_subagent_start(
                Some(parent_session_id),
                &subagent_id,
                json!({
                    "role": &role,
                    "child_session_id": &child_session_id,
                    "prompt": &child_prompt,
                }),
            ) {
                Ok(outcome) => outcome,
                Err(err) => {
                    if let Some(mut guard) = worktree_guard.take() {
                        guard.cleanup_now();
                    }
                    let reason = format!("SubagentStart hook failed: {err}");
                    self.fail_subagent_start(
                        &subagent_id,
                        parent_session_id,
                        parent_turn_id,
                        parent_call_id,
                        &reason,
                    );
                    return Err(HarnessError::Agent(reason));
                }
            };
            let notices: Vec<String> = outcome
                .injected_messages
                .into_iter()
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
                .collect();
            match outcome.decision {
                HookDecisionKind::Deny | HookDecisionKind::Ask => {
                    if let Some(mut guard) = worktree_guard.take() {
                        guard.cleanup_now();
                    }
                    let mut reason = outcome.reason.unwrap_or_else(|| {
                        if outcome.decision == HookDecisionKind::Deny {
                            format!("subagent `{role}` denied by SubagentStart hook")
                        } else {
                            format!("subagent `{role}` requires approval via SubagentStart hook")
                        }
                    });
                    if !notices.is_empty() {
                        reason.push_str(" (hook notice: ");
                        reason.push_str(&notices.join("; "));
                        reason.push(')');
                    }
                    self.fail_subagent_start(
                        &subagent_id,
                        parent_session_id,
                        parent_turn_id,
                        parent_call_id,
                        &reason,
                    );
                    return Err(HarnessError::Agent(reason));
                }
                HookDecisionKind::Allow => {
                    if let Some(modified) = outcome.modified_input
                        && let Some(rewritten) = modified
                            .get("prompt")
                            .and_then(|v| v.as_str())
                            .or_else(|| modified.as_str())
                        && !rewritten.trim().is_empty()
                    {
                        child_prompt = rewritten.to_owned();
                    }
                    if !notices.is_empty() {
                        child_prompt.push_str("\n\n[Hook context]\n");
                        child_prompt.push_str(&notices.join("\n"));
                    }
                }
            }
        }

        let _child_skill_guard =
            self.propagate_parent_active_skills(parent_session_id, &child_session_id);

        child_system_instructions.extend(self.parent_prefix_provider_injections(parent_session_id));

        let mcp_servers = self
            .mcp
            .as_ref()
            .map(|mcp| ChildMcpServers::start(mcp, &child_session_id));
        let child_tools = LiliaContextPrefixOrder::order_tool_descriptors(
            &self
                .tools
                .list(AgentToolListRequest {
                    profile_id: Some(child_profile.profile_id.clone()),
                })
                .tools,
        );
        let child_tool_map: BTreeMap<String, AgentToolDescriptor> = child_tools
            .iter()
            .map(|d| (d.name.clone(), d.clone()))
            .collect();
        if let Some(tools) = &self.task_tools {
            let has_tool = |name: &str| child_tool_map.contains_key(name);
            let principles = principles_context(tools, parent_session_id, has_tool).into_iter();
            child_system_instructions.extend(principles.map(|principle| principle.text));
        }

        let (status, summary, mut output) = self.execute_child_loop(ChildLoopParams {
            subagent_id: &subagent_id,
            child_session_id: &child_session_id,
            parent_session_id,
            parent_turn_id,
            parent_call_id,
            role: &role,
            child_profile: &child_profile,
            child_system_instructions: &child_system_instructions,
            child_prompt: &child_prompt,
            prior_messages,
            child_tools: &child_tools,
            child_tool_map: &child_tool_map,
            child_permission_mode,
            write_permitted,
            isolated_worktree,
            effective_budget: &effective_budget,
            max_steps,
            model_name: &model_name,
            provider_hint: provider_hint.as_deref(),
            reasoning_effort: parent_reasoning_effort,
            cancel_flag: &cancel_flag,
            cancel_notify: &cancel_notify,
        });

        drop(mcp_servers);
        if let (Some(mcp), Some(guard)) = (&self.mcp, &worktree_guard) {
            // Windows does not remove a directory that processes work in.
            drop(mcp.clear_for_removal(&guard.worktree_path));
        }

        let already_cancelled = cancel_flag.load(Ordering::SeqCst);
        let final_status = if already_cancelled {
            SubAgentRunStatus::Cancelled
        } else {
            status
        };

        let mut worktree_path: Option<String> = None;
        let mut worktree_diff_summary: Option<String> = None;
        if let Some(mut guard) = worktree_guard {
            if already_cancelled || final_status == SubAgentRunStatus::Cancelled {
                guard.cleanup_now();
            } else if let Some(diff_summary) =
                inspect_worktree_changes(&guard.worktree_path, Some(&guard.base_commit))
            {
                let preserved = guard.worktree_path.display().to_string();
                let preserved_path = guard.worktree_path.clone();
                let base_commit = Some(guard.base_commit.clone());
                guard.disarm_preserve();
                if let Ok(mut wguard) = self.preserved_worktrees.lock() {
                    wguard.insert(
                        subagent_id.clone(),
                        PreservedSubagentWorktree {
                            parent_session_id: parent_session_id.to_owned(),
                            worktree_path: preserved_path,
                            base_commit,
                        },
                    );
                }
                self.persist_worktree_index();
                if !output.is_empty() {
                    output.push_str("\n\n");
                }
                output.push_str(&diff_summary);
                worktree_path = Some(preserved);
                worktree_diff_summary = Some(diff_summary);
            } else {
                guard.cleanup_now();
            }
        }

        if let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(&subagent_id)
        {
            // It may have been stopped since.
            if already_cancelled || entry.record.status != SubAgentRunStatus::Cancelled {
                entry.record.status = final_status.clone();
                entry.record.summary = summary.clone();
            }
            entry.active_tool_handle = None;
            if !already_cancelled {
                entry.event_count += 1;
            }
        }

        if !already_cancelled {
            self.record_parent_status(
                parent_session_id,
                parent_turn_id,
                parent_call_id,
                &subagent_id,
                final_status.clone(),
                &summary,
            );
        }

        if let Some(ref hook_engine) = hook_engine_opt {
            let stop_outcome = match hook_engine.run_subagent_stop(
                Some(parent_session_id),
                &subagent_id,
                json!({
                    "role": &role,
                    "child_session_id": &child_session_id,
                    "status": format!("{final_status:?}"),
                    "summary": &summary,
                }),
            ) {
                Ok(outcome) => outcome,
                Err(err) => {
                    let reason = format!("SubagentStop hook failed: {err}");
                    self.fail_subagent_start(
                        &subagent_id,
                        parent_session_id,
                        parent_turn_id,
                        parent_call_id,
                        &reason,
                    );
                    return Err(HarnessError::Agent(reason));
                }
            };
            let mut notices: Vec<String> = stop_outcome
                .injected_messages
                .into_iter()
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
                .collect();
            if let Some(reason_text) = stop_outcome
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                && !notices.iter().any(|n| n == reason_text)
            {
                notices.push(reason_text.to_owned());
            }
            if matches!(
                stop_outcome.decision,
                HookDecisionKind::Deny | HookDecisionKind::Ask
            ) {
                let mut reason = stop_outcome.reason.unwrap_or_else(|| {
                    if stop_outcome.decision == HookDecisionKind::Deny {
                        format!("subagent `{role}` stop denied by SubagentStop hook")
                    } else {
                        format!("subagent `{role}` stop requires approval via SubagentStop hook")
                    }
                });
                if !notices.is_empty() && !reason.contains(&notices[0]) {
                    reason.push_str(" (hook notice: ");
                    reason.push_str(&notices.join("; "));
                    reason.push(')');
                }
                self.fail_subagent_start(
                    &subagent_id,
                    parent_session_id,
                    parent_turn_id,
                    parent_call_id,
                    &reason,
                );
                return Err(HarnessError::Agent(reason));
            }
            if !notices.is_empty() {
                if !output.is_empty() {
                    output.push_str("\n\n");
                }
                output.push_str("[Hook notices]\n");
                output.push_str(&notices.join("\n"));
            }
        }

        Ok(SubagentRunOutcome {
            subagent_id,
            child_session_id,
            role,
            status: final_status,
            summary,
            output,
            effective_budget,
            effective_scope,
            worktree_path,
            worktree_diff_summary,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn fail_subagent_start(
        &self,
        subagent_id: &str,
        parent_session_id: &str,
        parent_turn_id: Option<&str>,
        parent_call_id: Option<&str>,
        reason: &str,
    ) {
        if let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(subagent_id)
            && entry.record.status != SubAgentRunStatus::Cancelled
        {
            entry.record.status = SubAgentRunStatus::Failed;
            entry.record.summary = reason.to_owned();
        }
        self.record_parent_status(
            parent_session_id,
            parent_turn_id,
            parent_call_id,
            subagent_id,
            SubAgentRunStatus::Failed,
            reason,
        );
    }

    fn propagate_parent_active_skills(
        &self,
        parent_session_id: &str,
        child_session_id: &str,
    ) -> Option<ChildActiveSkillGuard> {
        let map = self.active_session_skills.as_ref()?;
        let parent_skills = map
            .lock()
            .ok()
            .and_then(|guard| guard.get(parent_session_id).cloned())
            .filter(|s| !s.is_empty())?;
        if let Ok(mut guard) = map.lock() {
            guard.insert(child_session_id.to_owned(), parent_skills);
        }
        Some(ChildActiveSkillGuard {
            map: Arc::clone(map),
            child_session_id: child_session_id.to_owned(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn parent_prefix_provider_injections(&self, parent_session_id: &str) -> Vec<String> {
        let Ok(session) = self.sessions.get(AgentSessionGetRequest {
            session_id: parent_session_id.to_owned(),
        }) else {
            return Vec::new();
        };
        let Some(latest_turn_id) = session
            .events
            .iter()
            .rev()
            .find_map(|env| match &env.event {
                AgentEvent::ContextInjected {
                    turn_id,
                    provenance,
                    placement: ContextInjectionPlacement::Prefix,
                    ..
                } if provenance.source_kind == CONTEXT_SOURCE_PROVIDER => Some(turn_id.as_str()),
                _ => None,
            })
        else {
            return Vec::new();
        };
        session
            .events
            .iter()
            .filter_map(|env| match &env.event {
                AgentEvent::ContextInjected {
                    turn_id,
                    text,
                    provenance,
                    placement: ContextInjectionPlacement::Prefix,
                } if turn_id == latest_turn_id
                    && provenance.source_kind == CONTEXT_SOURCE_PROVIDER
                    && !text.trim().is_empty() =>
                {
                    Some(text.clone())
                }
                _ => None,
            })
            .collect()
    }

    fn execute_child_loop(
        &self,
        params: ChildLoopParams<'_>,
    ) -> (SubAgentRunStatus, String, String) {
        let ChildLoopParams {
            subagent_id,
            child_session_id,
            parent_session_id,
            parent_turn_id,
            parent_call_id,
            role,
            child_profile,
            child_system_instructions,
            child_prompt,
            prior_messages,
            child_tools,
            child_tool_map,
            child_permission_mode,
            write_permitted,
            isolated_worktree,
            effective_budget,
            max_steps,
            model_name,
            provider_hint,
            reasoning_effort,
            cancel_flag,
            cancel_notify,
        } = params;
        let turn_id = format!("turn-sub-{}", Uuid::new_v4());
        let mut messages: Vec<AgentMessage> = child_system_instructions
            .iter()
            .map(|inst| AgentMessage::system(inst.clone()))
            .collect();
        messages.extend(
            prior_messages
                .iter()
                .filter(|message| message.role != AgentRole::System)
                .cloned(),
        );
        let user_msg = AgentMessage::user(child_prompt.to_owned());
        messages.push(user_msg.clone());

        let mut child_seq: u64 = 1;
        let mut persisted_events = vec![AgentEventEnvelope {
            session_id: child_session_id.to_owned(),
            sequence: child_seq,
            meta: event_meta(format!("{turn_id}:{child_seq}"), now_unix_ms())
                .with_turn(turn_id.clone()),
            event: AgentEvent::UserMessage {
                turn_id: turn_id.clone(),
                content: child_prompt.to_owned(),
                metadata: Some(json!({
                    SUBAGENT_MODEL_META: { "model": model_name, "provider": provider_hint },
                })),
            },
        }];
        let mut persisted_messages: Vec<AgentMessage> = prior_messages.to_vec();
        persisted_messages.push(user_msg);

        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return (
                SubAgentRunStatus::Failed,
                "failed to create async runtime for subagent".into(),
                String::new(),
            );
        };

        let mut total_usage = AgentUsage::default();
        let mut total_cost: u64 = 0;

        for step in 0..max_steps {
            if cancel_flag.load(Ordering::SeqCst) {
                self.persist_child_transcript(
                    child_session_id,
                    persisted_messages,
                    persisted_events,
                );
                return (
                    SubAgentRunStatus::Cancelled,
                    "Cancelled by request".into(),
                    String::new(),
                );
            }

            let mut incoming = self.take_inbox(subagent_id);
            if step + 1 == max_steps && step > 0 {
                incoming.push(
                    "This is your last step. Do not call more tools; report what you found and what remains."
                        .to_owned(),
                );
            }
            for text in incoming {
                let message = AgentMessage::user(text);
                messages.push(message.clone());
                persisted_messages.push(message);
            }

            let step_label = format!("Step {}/{max_steps}: running {role}", step + 1);
            if let Ok(mut guard) = self.entries.lock()
                && let Some(entry) = guard.get_mut(subagent_id)
            {
                entry.record.summary = step_label.clone();
                if step > 0 {
                    entry.event_count += 1;
                }
            }
            self.emit_live_update(parent_session_id, subagent_id);
            if step > 0 {
                self.record_parent_status(
                    parent_session_id,
                    parent_turn_id,
                    parent_call_id,
                    subagent_id,
                    SubAgentRunStatus::Running,
                    &step_label,
                );
            }

            let mut gen_req = AgentModelGenerateRequest::new(model_name, messages.clone());
            gen_req.provider_hint = provider_hint.map(str::to_owned);
            gen_req.session_id = Some(child_session_id.to_owned());
            gen_req.turn_id = Some(turn_id.clone());
            gen_req.tools = child_tools.to_vec();
            gen_req.tools_explicit = true;
            gen_req.cache_policy = Some(child_profile.context.cache_policy.clone());
            if let Some(effort_val) = reasoning_effort.metadata_value() {
                gen_req.metadata = Some(json!({ "reasoningEffort": effort_val }));
            }

            let gen_outcome = rt.block_on(async {
                tokio::select! {
                    biased;
                    _ = cancel_notify.notified() => Err(AgentError::new("agent.cancelled", "subagent cancelled")),
                    timed = tokio::time::timeout(self.turn_timeout, self.model.generate_async(gen_req)) => {
                        match timed {
                            Ok(inner) => inner,
                            Err(_) => Err(AgentError::new("agent.timeout", "subagent model step timed out")),
                        }
                    }
                }
            });

            // An answer is paid for also if the subagent was cancelled meanwhile.
            if let Ok(generated) = &gen_outcome {
                child_seq += 1;
                let mut used = AgentEventEnvelope {
                    session_id: child_session_id.to_owned(),
                    sequence: child_seq,
                    meta: event_meta(format!("{turn_id}:{child_seq}"), now_unix_ms())
                        .with_turn(turn_id.clone()),
                    event: AgentEvent::Usage {
                        turn_id: turn_id.clone(),
                        usage: generated.usage.clone(),
                    },
                };
                self.answering_models.record_in(&mut used);
                persisted_events.push(used);
            }

            if cancel_flag.load(Ordering::SeqCst) {
                self.persist_child_transcript(
                    child_session_id,
                    persisted_messages,
                    persisted_events,
                );
                return (
                    SubAgentRunStatus::Cancelled,
                    "Cancelled by request".into(),
                    String::new(),
                );
            }

            let generated = match gen_outcome {
                Ok(res) => res,
                Err(err) => {
                    self.persist_child_transcript(
                        child_session_id,
                        persisted_messages,
                        persisted_events,
                    );
                    return (
                        SubAgentRunStatus::Failed,
                        format!(
                            "{role} subagent model error ({}): {}",
                            err.code, err.message
                        ),
                        String::new(),
                    );
                }
            };

            total_usage.input_tokens = total_usage
                .input_tokens
                .saturating_add(generated.usage.input_tokens);
            total_usage.output_tokens = total_usage
                .output_tokens
                .saturating_add(generated.usage.output_tokens);
            total_usage.cache_read_tokens = total_usage
                .cache_read_tokens
                .saturating_add(generated.usage.cache_read_tokens);
            total_usage.cache_creation_tokens = total_usage
                .cache_creation_tokens
                .saturating_add(generated.usage.cache_creation_tokens);
            total_usage.total_tokens = total_usage
                .total_tokens
                .saturating_add(generated.usage.total_tokens);
            total_cost = total_cost.saturating_add(generated.cost_microunits);

            messages.push(generated.message.clone());
            persisted_messages.push(generated.message.clone());

            if effective_budget
                .max_total_tokens
                .is_some_and(|limit| total_usage.total_tokens > limit)
                || effective_budget
                    .max_cost_microunits
                    .is_some_and(|limit| total_cost > limit)
            {
                self.persist_child_transcript(
                    child_session_id,
                    persisted_messages,
                    persisted_events,
                );
                return (
                    SubAgentRunStatus::Failed,
                    format!("{role} subagent exceeded delegation token/cost budget"),
                    generated.message.content,
                );
            }

            if !generated.tool_calls.is_empty() {
                let step_label = format!(
                    "{role} subagent running {} ({})",
                    generated.tool_calls[0].name,
                    generated.tool_calls.len()
                );
                self.flush_child_step(
                    subagent_id,
                    child_session_id,
                    Some(&step_label),
                    &mut persisted_messages,
                    &mut persisted_events,
                    false,
                );
            }

            if generated.tool_calls.is_empty()
                && step + 1 < max_steps
                && self.has_inbox(subagent_id)
            {
                continue;
            }
            if generated.tool_calls.is_empty() {
                let output = generated.message.content.trim().to_owned();
                let summary = if output.is_empty() {
                    format!("{role} subagent completed")
                } else {
                    truncate_summary(&output, 200)
                };
                child_seq += 1;
                persisted_events.push(AgentEventEnvelope {
                    session_id: child_session_id.to_owned(),
                    sequence: child_seq,
                    meta: event_meta(format!("{turn_id}:{child_seq}"), now_unix_ms())
                        .with_turn(turn_id.clone()),
                    event: AgentEvent::FinalResponse {
                        turn_id: turn_id.clone(),
                        summary: summary.clone(),
                        result: None,
                    },
                });
                self.persist_child_transcript(
                    child_session_id,
                    persisted_messages,
                    persisted_events,
                );
                return (SubAgentRunStatus::Completed, summary, output);
            }

            // Execute child tool calls directly against their target protocol runner so the
            // parent's occupied ToolRouter slot never blocks child tool calls.
            let mut executed_tools: Vec<String> = Vec::new();
            for tool_call in generated.tool_calls {
                executed_tools.push(tool_call.name.clone());
                if cancel_flag.load(Ordering::SeqCst) {
                    self.persist_child_transcript(
                        child_session_id,
                        persisted_messages,
                        persisted_events,
                    );
                    return (
                        SubAgentRunStatus::Cancelled,
                        "Cancelled by request".into(),
                        String::new(),
                    );
                }

                child_seq += 1;
                persisted_events.push(AgentEventEnvelope {
                    session_id: child_session_id.to_owned(),
                    sequence: child_seq,
                    meta: event_meta(format!("{turn_id}:{child_seq}"), now_unix_ms())
                        .with_turn(turn_id.clone()),
                    event: AgentEvent::ToolCallStarted {
                        turn_id: turn_id.clone(),
                        call_id: tool_call.call_id.clone(),
                        name: tool_call.name.clone(),
                        input: tool_call.input.clone(),
                    },
                });

                // The user may have lowered it since the subagent started.
                let mode_now = self.child_mode(parent_session_id, child_session_id);
                let child_permission_mode = mode_now.map_or(child_permission_mode, |now| {
                    let own = LiliaPermissionMode::from_agent_mode(child_permission_mode);
                    own.at_most(now).as_agent_mode()
                });
                let (tool_content, is_error, err_opt) = match child_tool_map.get(&tool_call.name) {
                    None => {
                        let err = AgentError::new(
                            "agent.permission.denied",
                            format!(
                                "tool `{}` is not allowed in subagent delegation scope",
                                tool_call.name
                            ),
                        );
                        (
                            serde_json::to_string(&err).unwrap_or_else(|_| err.message.clone()),
                            true,
                            Some(err),
                        )
                    }
                    Some(descriptor)
                        if !write_permitted
                            && matches!(
                                descriptor.side_effect,
                                ToolSideEffect::WorkspaceWrite | ToolSideEffect::ExternalWrite
                            ) =>
                    {
                        let err = AgentError::new(
                            "agent.permission.read_only",
                            format!(
                                "tool `{}` write access is not permitted in this subagent scope",
                                tool_call.name
                            ),
                        );
                        (
                            serde_json::to_string(&err).unwrap_or_else(|_| err.message.clone()),
                            true,
                            Some(err),
                        )
                    }
                    Some(descriptor)
                        if child_permission_mode == AgentPermissionMode::ReadOnly
                            && (crate::plan_mode::is_mutating_tool_blocked_in_plan_mode(
                                &tool_call.name,
                                Some(descriptor),
                            ) || (descriptor.side_effect != ToolSideEffect::None
                                && descriptor.side_effect != ToolSideEffect::WorkspaceRead)) =>
                    {
                        let err = AgentError::new(
                            "agent.permission.read_only",
                            format!(
                                "tool `{}` is blocked in read-only subagent mode",
                                tool_call.name
                            ),
                        );
                        (
                            serde_json::to_string(&err).unwrap_or_else(|_| err.message.clone()),
                            true,
                            Some(err),
                        )
                    }
                    Some(descriptor) => {
                        let effective_input = if let Some(hook) = &self.tool_hook {
                            match hook.before_tool_call(
                                &tool_call.name,
                                &tool_call.input,
                                Some(child_session_id),
                            ) {
                                Ok(SubagentHookDecision::Allow) => Ok(tool_call.input.clone()),
                                Ok(SubagentHookDecision::ModifyInput(modified)) => Ok(modified),
                                Ok(SubagentHookDecision::Deny(reason)) => {
                                    Err(AgentError::new("agent.permission.denied", reason))
                                }
                                Err(err) => Err(err),
                            }
                        } else {
                            Ok(tool_call.input.clone())
                        };
                        let parent_is_bypass = mode_now == Some(LiliaPermissionMode::Bypass);
                        let broker_approval = if let Ok(ref eff_in) = effective_input
                            && descriptor.requires_approval
                            && !subagent_tool_auto_approved(
                                descriptor,
                                eff_in,
                                isolated_worktree,
                                write_permitted,
                                child_permission_mode,
                                parent_is_bypass,
                            ) {
                            let broker = self.approval_broker.read().ok().and_then(|g| g.clone());
                            let perm_req = PermissionRequest {
                                session_id: child_session_id.to_owned(),
                                turn_id: turn_id.clone(),
                                action_id: tool_call.call_id.clone(),
                                tool: tool_call.name.clone(),
                                side_effect: descriptor.side_effect,
                                summary: format!(
                                    "Subagent ({role}) requests tool `{}`",
                                    tool_call.name
                                ),
                                version: 1,
                            };
                            let decision = if self.parent_allows_tool(
                                parent_session_id,
                                &tool_call.name,
                                eff_in,
                            ) {
                                Some(PermissionDecisionKind::Approved)
                            } else {
                                self.set_awaiting_approval(subagent_id, true);
                                self.emit_live_update(parent_session_id, subagent_id);
                                let broker =
                                    broker.filter(|_| !self.is_unattended(child_session_id));
                                let decision = broker.and_then(|broker| {
                                    broker.request_approval(
                                        parent_session_id,
                                        subagent_id,
                                        &perm_req,
                                        eff_in,
                                        &|| self.cancel_flag_of(subagent_id),
                                    )
                                });
                                self.set_awaiting_approval(subagent_id, false);
                                self.emit_live_update(parent_session_id, subagent_id);
                                decision
                            };
                            match decision {
                                Some(PermissionDecisionKind::Approved) => {
                                    Ok(Some(AgentToolApproval {
                                        request: perm_req,
                                        decision: PermissionDecision {
                                            session_id: child_session_id.to_owned(),
                                            turn_id: turn_id.clone(),
                                            action_id: tool_call.call_id.clone(),
                                            version: 1,
                                            decision: PermissionDecisionKind::Approved,
                                        },
                                    }))
                                }
                                Some(_) => Err(AgentError::new(
                                    "agent.permission.denied",
                                    format!(
                                        "tool `{}` approval was denied by parent",
                                        tool_call.name
                                    ),
                                )),
                                None => Err(AgentError::new(
                                    "agent.permission.read_only",
                                    format!(
                                        "tool `{}` requires interactive approval and cannot run unattended in subagent",
                                        tool_call.name
                                    ),
                                )),
                            }
                        } else {
                            Ok(None)
                        };
                        let broker_approval = broker_approval.and_then(|approval| {
                            if let (Some(hook), Ok(input)) = (&self.tool_hook, &effective_input) {
                                hook.before_run(&tool_call.name, input, Some(child_session_id))?;
                            }
                            Ok(approval)
                        });
                        match (effective_input, broker_approval) {
                            (Err(err), _) | (_, Err(err)) => (
                                serde_json::to_string(&err).unwrap_or_else(|_| err.message.clone()),
                                true,
                                Some(err),
                            ),
                            (Ok(effective_input), Ok(broker_approval)) => {
                                let tool_live = format!(
                                    "Step {}/{max_steps}: running {role} -> {}",
                                    step + 1,
                                    tool_call.name
                                );
                                if let Ok(mut guard) = self.entries.lock()
                                    && let Some(entry) = guard.get_mut(subagent_id)
                                {
                                    entry.record.summary = tool_live;
                                    entry.event_count += 1;
                                }
                                self.emit_live_update(parent_session_id, subagent_id);
                                let approval = if let Some(approved) = broker_approval {
                                    Some(approved)
                                } else if descriptor.requires_approval
                                    && subagent_tool_auto_approved(
                                        descriptor,
                                        &effective_input,
                                        isolated_worktree,
                                        write_permitted,
                                        child_permission_mode,
                                        parent_is_bypass,
                                    )
                                {
                                    Some(AgentToolApproval {
                                        request: PermissionRequest {
                                            session_id: child_session_id.to_owned(),
                                            turn_id: turn_id.clone(),
                                            action_id: tool_call.call_id.clone(),
                                            tool: tool_call.name.clone(),
                                            side_effect: descriptor.side_effect,
                                            summary: format!(
                                                "Isolated worktree write by subagent `{subagent_id}`"
                                            ),
                                            version: 1,
                                        },
                                        decision: PermissionDecision {
                                            session_id: child_session_id.to_owned(),
                                            turn_id: turn_id.clone(),
                                            action_id: tool_call.call_id.clone(),
                                            version: 1,
                                            decision: PermissionDecisionKind::Approved,
                                        },
                                    })
                                } else {
                                    None
                                };
                                let exec_req = AgentToolExecuteRequest {
                                    call_id: Some(tool_call.call_id.clone()),
                                    name: tool_call.name.clone(),
                                    input: effective_input.clone(),
                                    session_id: Some(child_session_id.to_owned()),
                                    approval,
                                    context: None,
                                    permission_mode: child_permission_mode,
                                };
                                let payload = match descriptor.target_payload_mode {
                                    ToolTargetPayloadMode::ExecutionRequest => {
                                        serde_json::to_value(&exec_req).unwrap_or(Value::Null)
                                    }
                                    ToolTargetPayloadMode::RawInput => effective_input.clone(),
                                };
                                let task = Task::new(
                                    format!("sub-tool:{subagent_id}:{}", tool_call.call_id),
                                    descriptor.target_protocol_id.clone(),
                                    payload,
                                );
                                let batch = TaskBatch::one(
                                    format!("sub-tool-batch:{subagent_id}:{}", tool_call.call_id),
                                    task,
                                );
                                let submitted = self.client.submit_batch(batch);
                                let (result_text, is_error, err_opt) = match submitted {
                                    Ok(handles) if !handles.is_empty() => {
                                        let handle = handles[0].clone();
                                        if let Ok(mut guard) = self.entries.lock()
                                            && let Some(entry) = guard.get_mut(subagent_id)
                                        {
                                            entry.active_tool_handle = Some(handle.clone());
                                        }
                                        if cancel_flag.load(Ordering::SeqCst) {
                                            let _ = self.client.cancel_task(&handle);
                                        }
                                        let outcome = self
                                            .client
                                            .wait_outcome(&handle, Some(self.turn_timeout));
                                        if matches!(outcome, Ok(None) | Err(_)) {
                                            let _ = self.client.cancel_task(&handle);
                                        }
                                        if !matches!(
                                            outcome,
                                            Ok(Some(
                                                TaskOutcome::Completed { .. }
                                                    | TaskOutcome::Failed { .. }
                                            ))
                                        ) && let Some(hook) = &self.tool_hook
                                        {
                                            hook.on_abandoned(
                                                &tool_call.name,
                                                &effective_input,
                                                Some(child_session_id),
                                            );
                                        }
                                        if let Ok(mut guard) = self.entries.lock()
                                            && let Some(entry) = guard.get_mut(subagent_id)
                                        {
                                            entry.active_tool_handle = None;
                                        }
                                        match outcome {
                                            Ok(Some(TaskOutcome::Completed {
                                                output: Some(val),
                                                ..
                                            })) => {
                                                if let Some(hook) = &self.tool_hook {
                                                    hook.after_tool_call(
                                                        &tool_call.name,
                                                        &effective_input,
                                                        &val,
                                                        Some(child_session_id),
                                                    );
                                                }
                                                (val.to_string(), false, None)
                                            }
                                            Ok(Some(TaskOutcome::Completed {
                                                output: None,
                                                ..
                                            })) => {
                                                if let Some(hook) = &self.tool_hook {
                                                    hook.after_tool_call(
                                                        &tool_call.name,
                                                        &effective_input,
                                                        &Value::Null,
                                                        Some(child_session_id),
                                                    );
                                                }
                                                ("{}".into(), false, None)
                                            }
                                            Ok(Some(TaskOutcome::Failed { error, .. })) => {
                                                let err = AgentError::new(
                                                    error.code,
                                                    format!("{:?}", error.evidence),
                                                );
                                                (
                                                    serde_json::to_string(&err)
                                                        .unwrap_or_else(|_| err.message.clone()),
                                                    true,
                                                    Some(err),
                                                )
                                            }
                                            Ok(Some(TaskOutcome::Cancelled { .. })) => {
                                                let err = AgentError::new(
                                                    "agent.cancelled",
                                                    "subagent tool call cancelled",
                                                );
                                                (
                                                    serde_json::to_string(&err)
                                                        .unwrap_or_else(|_| err.message.clone()),
                                                    true,
                                                    Some(err),
                                                )
                                            }
                                            Ok(other) => {
                                                let err = AgentError::new(
                                                    "agent.tool_failed",
                                                    format!(
                                                        "unexpected child tool outcome: {other:?}"
                                                    ),
                                                );
                                                (
                                                    serde_json::to_string(&err)
                                                        .unwrap_or_else(|_| err.message.clone()),
                                                    true,
                                                    Some(err),
                                                )
                                            }
                                            Err(err) => {
                                                let aerr = AgentError::new(
                                                    "agent.tool_failed",
                                                    err.to_string(),
                                                );
                                                (
                                                    serde_json::to_string(&aerr)
                                                        .unwrap_or_else(|_| aerr.message.clone()),
                                                    true,
                                                    Some(aerr),
                                                )
                                            }
                                        }
                                    }
                                    Ok(_) => {
                                        let err = AgentError::new(
                                            "agent.tool_failed",
                                            "submit_batch returned no task handle",
                                        );
                                        (
                                            serde_json::to_string(&err)
                                                .unwrap_or_else(|_| err.message.clone()),
                                            true,
                                            Some(err),
                                        )
                                    }
                                    Err(err) => {
                                        let aerr =
                                            AgentError::new("agent.tool_failed", err.to_string());
                                        (
                                            serde_json::to_string(&aerr)
                                                .unwrap_or_else(|_| aerr.message.clone()),
                                            true,
                                            Some(aerr),
                                        )
                                    }
                                };
                                if let Some(ref err) = err_opt
                                    && let Some(hook) = &self.tool_hook
                                {
                                    hook.on_tool_failure(
                                        &tool_call.name,
                                        &effective_input,
                                        &err.code,
                                        &err.message,
                                        Some(child_session_id),
                                    );
                                }
                                (result_text, is_error, err_opt)
                            }
                        }
                    }
                };

                child_seq += 1;
                persisted_events.push(AgentEventEnvelope {
                    session_id: child_session_id.to_owned(),
                    sequence: child_seq,
                    meta: event_meta(format!("{turn_id}:{child_seq}"), now_unix_ms())
                        .with_turn(turn_id.clone()),
                    event: AgentEvent::ToolCallCompleted {
                        turn_id: turn_id.clone(),
                        call_id: tool_call.call_id.clone(),
                        summary: tool_call.name.clone(),
                        details: None,
                    },
                });

                let tool_msg = AgentMessage {
                    role: AgentRole::Tool,
                    content: tool_content,
                    name: Some(tool_call.name),
                    metadata: serde_json::to_value(AgentToolResultMetadata {
                        call_id: tool_call.call_id,
                        output_ref: None,
                        is_error,
                        error: err_opt,
                    })
                    .ok(),
                    parts: Vec::new(),
                };
                messages.push(tool_msg.clone());
                persisted_messages.push(tool_msg);
            }
            let step_progress = format!(
                "Step {}/{max_steps}: completed {} ({})",
                step + 1,
                if executed_tools.len() == 1 {
                    "tool"
                } else {
                    "tools"
                },
                executed_tools.join(", ")
            );
            self.flush_child_step(
                subagent_id,
                child_session_id,
                Some(&step_progress),
                &mut persisted_messages,
                &mut persisted_events,
                false,
            );
            self.record_parent_status(
                parent_session_id,
                parent_turn_id,
                parent_call_id,
                subagent_id,
                SubAgentRunStatus::Running,
                &step_progress,
            );
        }

        self.persist_child_transcript(child_session_id, persisted_messages, persisted_events);
        (
            SubAgentRunStatus::Failed,
            format!("{role} subagent exceeded max_steps ({max_steps})"),
            String::new(),
        )
    }

    fn persist_child_transcript(
        &self,
        child_session_id: &str,
        messages: Vec<AgentMessage>,
        events: Vec<AgentEventEnvelope>,
    ) {
        if messages.is_empty() && events.is_empty() {
            return;
        }
        let _ = self.sessions.append(AgentSessionAppendRequest {
            session_id: child_session_id.to_owned(),
            messages,
            events,
            advance_turn: true,
        });
    }

    fn flush_child_step(
        &self,
        subagent_id: &str,
        child_session_id: &str,
        summary: Option<&str>,
        pending_messages: &mut Vec<AgentMessage>,
        pending_events: &mut Vec<AgentEventEnvelope>,
        advance_turn: bool,
    ) {
        let messages = std::mem::take(pending_messages);
        let events = std::mem::take(pending_events);
        let added_events = events.len();
        if !messages.is_empty() || !events.is_empty() {
            let _ = self.sessions.append(AgentSessionAppendRequest {
                session_id: child_session_id.to_owned(),
                messages,
                events,
                advance_turn,
            });
        }
        if (added_events > 0 || summary.is_some())
            && let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(subagent_id)
        {
            entry.event_count = entry.event_count.saturating_add(added_events);
            if let Some(text) = summary {
                entry.record.summary = truncate_summary(text, 200);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_parent_status(
        &self,
        parent_session_id: &str,
        parent_turn_id: Option<&str>,
        parent_event_id: Option<&str>,
        child_run_id: &str,
        status: SubAgentRunStatus,
        summary: &str,
    ) {
        self.emit_live_update(parent_session_id, child_run_id);
        let pending = PendingParentStatus {
            parent_turn_id: parent_turn_id.map(str::to_owned),
            parent_event_id: parent_event_id.map(str::to_owned),
            child_run_id: child_run_id.to_owned(),
            status,
            summary: summary.to_owned(),
            at_ms: now_unix_ms(),
        };
        let Ok(mut statuses) = self.parent_statuses.lock() else {
            return;
        };
        // The subagent may still report a step it was in when it was stopped.
        if pending.status != SubAgentRunStatus::Cancelled && self.is_stopped(child_run_id) {
            return;
        }
        statuses
            .pending
            .entry(parent_session_id.to_owned())
            .or_default()
            .push(pending);
        if !statuses.running_turns.contains(parent_session_id) {
            self.write_pending_statuses(&mut statuses, parent_session_id);
        }
    }

    fn is_stopped(&self, subagent_id: &str) -> bool {
        self.entries.lock().is_ok_and(|guard| {
            guard
                .get(subagent_id)
                .is_some_and(|entry| entry.cancel_flag.load(Ordering::SeqCst))
        })
    }

    fn append_parent_statuses_now(
        &self,
        parent_session_id: &str,
        statuses: Vec<PendingParentStatus>,
    ) {
        if statuses.is_empty() {
            return;
        }
        let Ok(session) = self.sessions.get(AgentSessionGetRequest {
            session_id: parent_session_id.to_owned(),
        }) else {
            return;
        };
        let fallback_turn = session
            .events
            .iter()
            .rev()
            .find_map(|env| env.meta.turn_id.clone())
            .unwrap_or_else(|| "subagent".to_owned());
        let mut next_seq = session.next_event_sequence;
        let mut envelopes = Vec::with_capacity(statuses.len());
        for item in statuses {
            next_seq = next_seq.saturating_add(1);
            let turn_id = item.parent_turn_id.unwrap_or_else(|| fallback_turn.clone());
            let mut meta =
                event_meta(format!("subagent-{next_seq}"), item.at_ms).with_turn(turn_id.clone());
            if let Some(parent_ev) = item.parent_event_id {
                meta.parent_event_id = Some(parent_ev);
            }
            envelopes.push(AgentEventEnvelope {
                session_id: parent_session_id.to_owned(),
                sequence: next_seq,
                meta,
                event: AgentEvent::SubAgentStatus {
                    turn_id,
                    status: SubAgentStatusUpdate {
                        child_run_id: item.child_run_id,
                        status: item.status,
                        summary: item.summary,
                        details: None,
                    },
                },
            });
        }
        let _ = self.sessions.append(AgentSessionAppendRequest {
            session_id: parent_session_id.to_owned(),
            messages: Vec::new(),
            events: envelopes,
            advance_turn: false,
        });
    }
}

pub fn tools_plugin(manager: Arc<SubagentManager>) -> PluginBuilder {
    PluginBuilder::new(SUBAGENT_PLUGIN_ID)
        .protocol::<SubagentToolProtocol>()
        .runner(Box::new(SubagentToolRunner::new(manager)))
}

#[derive(Clone)]
pub struct SubagentToolRunner {
    descriptor: RunnerDescriptor,
    manager: Arc<SubagentManager>,
}

impl SubagentToolRunner {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        let descriptor = orchestration_runner(SUBAGENT_RUNNER_ID, SUBAGENT_PLUGIN_ID)
            .accepts::<SubagentToolProtocol>()
            .build();
        Self {
            descriptor,
            manager,
        }
    }

    fn run_task(&self, task: &Task) -> RuntimeResult<RunnerResult> {
        if task.protocol_id != SUBAGENT_TOOL_PROTOCOL {
            return Err(unsupported_protocol(SUBAGENT_PLUGIN_ID, task));
        }
        let request: AgentToolExecuteRequest = task_payload(SUBAGENT_PLUGIN_ID, task)?;
        let output = self
            .execute_tool(&request)
            .map_err(|err| runtime_failure(SUBAGENT_PLUGIN_ID, &task.task_id, err))?;
        result_event(task.task_id.clone(), "lilia.subagent.tool.executed", output)
    }

    fn execute_tool(&self, request: &AgentToolExecuteRequest) -> Result<Value, AgentError> {
        let parent_session_id = request.session_id.as_deref().ok_or_else(|| {
            AgentError::invalid_input("subagent tools require an active session_id")
        })?;

        match request.name.as_str() {
            SUBAGENT_SPAWN_TOOL_NAME => {
                let spawn_req: SubagentSpawnRequest = serde_json::from_value(request.input.clone())
                    .map_err(|err| {
                        AgentError::invalid_input(format!("invalid subagent.spawn input: {err}"))
                    })?;
                if spawn_req.background {
                    let ids = self
                        .manager
                        .spawn_background(
                            parent_session_id,
                            request.call_id.as_deref(),
                            request.permission_mode,
                            spawn_req,
                            &[],
                        )
                        .map_err(|err| AgentError::new("subagent.spawn_failed", err.to_string()))?;
                    return Ok(json!({ "status": "running", "subagent_ids": ids }));
                }
                let result = self
                    .manager
                    .spawn_for_session(
                        parent_session_id,
                        None,
                        request.call_id.as_deref(),
                        request.permission_mode,
                        spawn_req,
                    )
                    .map_err(|err| AgentError::new("subagent.spawn_failed", err.to_string()))?;
                serde_json::to_value(result)
                    .map_err(|err| AgentError::invalid_input(err.to_string()))
            }
            SUBAGENT_LIST_TOOL_NAME => {
                let records = self.manager.list_for_parent(parent_session_id);
                Ok(json!({ "subagents": records }))
            }
            SUBAGENT_CANCEL_TOOL_NAME => {
                let subagent_id = request
                    .input
                    .get("subagent_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AgentError::invalid_input(
                            "subagent.cancel requires non-empty `subagent_id`",
                        )
                    })?;
                let cancelled = self
                    .manager
                    .cancel_by_turn(parent_session_id, subagent_id)
                    .map_err(|err| AgentError::new("subagent.cancel_failed", err.to_string()))?;
                Ok(json!({ "subagent_id": subagent_id, "cancelled": cancelled }))
            }
            SUBAGENT_WAIT_TOOL_NAME => {
                #[derive(Deserialize)]
                struct WaitInput {
                    #[serde(default)]
                    subagent_ids: Vec<String>,
                    #[serde(default)]
                    timeout_seconds: Option<u64>,
                }
                let input: WaitInput =
                    serde_json::from_value(request.input.clone()).map_err(|err| {
                        AgentError::invalid_input(format!("invalid subagent.wait input: {err}"))
                    })?;
                let timeout = input
                    .timeout_seconds
                    .unwrap_or(DEFAULT_SUBAGENT_WAIT_SECS)
                    .min(MAX_SUBAGENT_WAIT_SECS);
                let (finished, running) = self.manager.wait_background(
                    parent_session_id,
                    &input.subagent_ids,
                    Some(Duration::from_secs(timeout)),
                    &|| false,
                );
                Ok(json!({ "finished": finished, "still_running": running }))
            }
            SUBAGENT_SEND_MESSAGE_TOOL_NAME => {
                let field = |key: &str| {
                    request
                        .input
                        .get(key)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                };
                let id = self
                    .manager
                    .send_message(
                        parent_session_id,
                        field("subagent_id"),
                        field("message"),
                        request.permission_mode,
                    )
                    .map_err(|err| AgentError::new("subagent.message_failed", err.to_string()))?;
                Ok(json!({ "status": "running", "subagent_id": id }))
            }
            other => Err(AgentError::not_found(format!(
                "unknown subagent tool `{other}`"
            ))),
        }
    }
}

impl Runner for SubagentToolRunner {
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

fn normalize_spawn_tasks(
    request: &SubagentSpawnRequest,
) -> Result<Vec<SubagentTaskSpec>, HarnessError> {
    if !request.tasks.is_empty() {
        let mut out = Vec::with_capacity(request.tasks.len());
        for mut task in request.tasks.clone() {
            task.prompt = task.prompt.trim().to_owned();
            if task.prompt.is_empty() {
                return Err(HarnessError::Agent(
                    "subagent task prompt must not be empty".into(),
                ));
            }
            if task.allowed_tools.is_empty() && !request.allowed_tools.is_empty() {
                task.allowed_tools = request.allowed_tools.clone();
            }
            if task.max_steps.is_none() {
                task.max_steps = request.max_steps;
            }
            if task.max_total_tokens.is_none() {
                task.max_total_tokens = request.max_total_tokens;
            }
            task.read_only = task.read_only || request.read_only;
            task.inherit_conversation = task.inherit_conversation || request.inherit_conversation;
            task.isolate_worktree = task.isolate_worktree || request.isolate_worktree;
            out.push(task);
        }
        return Ok(out);
    }

    let prompt = request
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            HarnessError::Agent(
                "subagent.spawn requires either non-empty `prompt` or non-empty `tasks`".into(),
            )
        })?;

    Ok(vec![SubagentTaskSpec {
        prompt: prompt.to_owned(),
        role: request.role.clone(),
        allowed_tools: request.allowed_tools.clone(),
        max_steps: request.max_steps,
        max_total_tokens: request.max_total_tokens,
        read_only: request.read_only,
        inherit_conversation: request.inherit_conversation,
        isolate_worktree: request.isolate_worktree,
    }])
}

struct ChildToolProfileCleanupGuard {
    tools: ToolRegistry,
    profile: AgentRuntimeProfile,
}

impl ChildToolProfileCleanupGuard {
    fn new(tools: ToolRegistry, profile: AgentRuntimeProfile) -> Self {
        Self { tools, profile }
    }
}

impl Drop for ChildToolProfileCleanupGuard {
    fn drop(&mut self) {
        let mut empty = self.profile.clone();
        empty.plugins.clear();
        self.tools.configure_profile(&empty);
    }
}

fn subagent_tool_auto_approved(
    descriptor: &AgentToolDescriptor,
    input: &Value,
    isolated_worktree: bool,
    write_permitted: bool,
    child_permission_mode: AgentPermissionMode,
    parent_is_bypass: bool,
) -> bool {
    if (!isolated_worktree && !parent_is_bypass)
        || !write_permitted
        || child_permission_mode == AgentPermissionMode::ReadOnly
    {
        return false;
    }
    if runs_shell_command(&descriptor.name) {
        let (cmd, paths) = extract_command_and_paths_from_args(input);
        let cwd_safe = paths.iter().all(|p| {
            let candidate = Path::new(p);
            !candidate.is_absolute() && !p.contains("..")
        });
        return cwd_safe && cmd.as_deref().is_some_and(is_safe_bypass_command);
    }
    if parent_is_bypass {
        return true;
    }
    descriptor.side_effect == ToolSideEffect::WorkspaceWrite
}

/// The MCP servers a child uses, in its worktree or the directory of its parent.
struct ChildMcpServers<'a> {
    mcp: &'a McpDirectories,
    user: McpUser,
}

impl<'a> ChildMcpServers<'a> {
    fn start(mcp: &'a McpDirectories, child_session_id: &str) -> Self {
        let user = McpUser::Work(child_session_id.to_owned());
        mcp.start(
            user.clone(),
            mcp.place_of_session(child_session_id),
            &|| false,
        );
        Self { mcp, user }
    }
}

impl Drop for ChildMcpServers<'_> {
    fn drop(&mut self) {
        self.mcp.leave(&self.user, || false);
    }
}

struct WorktreeIsolationGuard {
    parent_sandbox: WorkspaceSandbox,
    worktree_path: PathBuf,
    base_commit: String,
    child_session_id: String,
    overrides: SessionWorkspaceOverrides,
    git_lock: Arc<Mutex<()>>,
    preserve: bool,
}

impl WorktreeIsolationGuard {
    fn disarm_preserve(&mut self) {
        self.overrides.unregister(&self.child_session_id);
        self.preserve = true;
    }

    fn cleanup_now(&mut self) {
        self.overrides.unregister(&self.child_session_id);
        if !self.preserve {
            let _guard = self.git_lock.lock().ok();
            let _ = git_worktree_remove(&self.parent_sandbox, &self.worktree_path, true);
            self.preserve = true;
        }
    }
}

impl Drop for WorktreeIsolationGuard {
    fn drop(&mut self) {
        self.overrides.unregister(&self.child_session_id);
        if !self.preserve {
            let _guard = self.git_lock.lock().ok();
            let _ = git_worktree_remove(&self.parent_sandbox, &self.worktree_path, true);
        }
    }
}

fn worktree_index_path(lilia_home: &Path) -> PathBuf {
    lilia_home.join("worktrees").join("index.json")
}

fn load_worktree_index(lilia_home: &Path) -> BTreeMap<String, PreservedSubagentWorktree> {
    let path = worktree_index_path(lilia_home);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_worktree_index(
    lilia_home: &Path,
    entries: &BTreeMap<String, PreservedSubagentWorktree>,
) -> Result<(), HarnessError> {
    let path = worktree_index_path(lilia_home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", Uuid::new_v4()));
    let json = serde_json::to_string_pretty(entries)?;
    std::fs::write(&tmp, json)?;
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(HarnessError::Io(err));
    }
    Ok(())
}

fn derive_worktree_merge_base(
    parent_root: &Path,
    worktree_path: &Path,
) -> Result<String, HarnessError> {
    let parent_head_out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(parent_root)
        .output()
        .map_err(HarnessError::Io)?;
    if !parent_head_out.status.success() {
        return Err(HarnessError::Agent(
            "cannot merge legacy subagent worktree without `base_commit`: failed resolving parent HEAD".into(),
        ));
    }
    let parent_head = String::from_utf8_lossy(&parent_head_out.stdout)
        .trim()
        .to_owned();
    if parent_head.is_empty() {
        return Err(HarnessError::Agent(
            "cannot merge legacy subagent worktree without `base_commit`: empty parent HEAD".into(),
        ));
    }
    let mb_out = std::process::Command::new("git")
        .args(["merge-base", "HEAD", &parent_head])
        .current_dir(worktree_path)
        .output()
        .map_err(HarnessError::Io)?;
    if !mb_out.status.success() {
        return Err(HarnessError::Agent(format!(
            "cannot merge legacy subagent worktree without `base_commit`: git merge-base failed: {}",
            String::from_utf8_lossy(&mb_out.stderr).trim()
        )));
    }
    let base = String::from_utf8_lossy(&mb_out.stdout).trim().to_owned();
    if base.is_empty() {
        return Err(HarnessError::Agent(
            "cannot merge legacy subagent worktree without `base_commit`: no common merge-base"
                .into(),
        ));
    }
    Ok(base)
}

fn collect_untracked_files_recursive(
    sandbox: &WorkspaceSandbox,
    untracked: &[String],
    out: &mut Vec<String>,
) -> Result<(), HarnessError> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<String> = untracked.to_vec();
    while let Some(rel) = stack.pop() {
        let trimmed = rel.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() {
            continue;
        }
        let path = sandbox
            .resolve_existing(trimmed)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                let entry = entry?;
                if let Ok(child_rel) = sandbox.relative_path(&entry.path()) {
                    stack.push(child_rel);
                }
            }
        } else if meta.is_file() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out.sort();
    Ok(())
}

fn git_changed_files_against(worktree_path: &Path, revspec: &str) -> Vec<String> {
    let Ok(out) = std::process::Command::new("git")
        .args(["diff", "--name-only", "-z", "--no-renames", revspec])
        .current_dir(worktree_path)
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .split_terminator('\0')
        .map(ToOwned::to_owned)
        .collect()
}

fn git_diff_against_bounded(
    worktree_path: &Path,
    base_ref: &str,
    max_bytes: usize,
) -> (String, bool) {
    let Ok(out) = std::process::Command::new("git")
        .args(["diff", base_ref])
        .current_dir(worktree_path)
        .output()
    else {
        return (String::new(), false);
    };
    if !out.status.success() {
        return (String::new(), false);
    }
    if out.stdout.len() > max_bytes {
        let truncated = String::from_utf8_lossy(&out.stdout[..max_bytes]).into_owned();
        (truncated, true)
    } else {
        (String::from_utf8_lossy(&out.stdout).into_owned(), false)
    }
}

fn run_git_apply(
    parent_root: &Path,
    diff_bytes: &[u8],
    check_only: bool,
) -> Result<(), HarnessError> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("apply");
    if check_only {
        cmd.arg("--check");
    }
    cmd.args(["--whitespace=nowarn", "-"])
        .current_dir(parent_root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(HarnessError::Io)?;
    let stdin = child.stdin.take();
    let (apply_out, write_res) = std::thread::scope(|s| {
        let writer = stdin.map(|mut pipe| {
            s.spawn(move || -> std::io::Result<()> {
                use std::io::Write;
                pipe.write_all(diff_bytes)?;
                pipe.flush()?;
                Ok(())
            })
        });
        let output = child.wait_with_output();
        let write_result = match writer {
            Some(handle) => match handle.join() {
                Ok(res) => res,
                Err(_) => Err(std::io::Error::other(
                    "git apply stdin writer thread panicked",
                )),
            },
            None => Ok(()),
        };
        (output, write_result)
    });
    let apply_out = apply_out.map_err(HarnessError::Io)?;
    if !apply_out.status.success() {
        let phase = if check_only {
            "conflict check"
        } else {
            "apply"
        };
        return Err(HarnessError::Agent(format!(
            "git {phase} from subagent worktree failed: {}",
            String::from_utf8_lossy(&apply_out.stderr).trim()
        )));
    }
    write_res.map_err(HarnessError::Io)?;
    Ok(())
}

fn run_git_apply_3way_safe(
    parent_root: &Path,
    diff_bytes: &[u8],
    tracked_paths: &[String],
) -> Result<(), HarnessError> {
    let mut snapshots: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    for rel in tracked_paths {
        let abs = parent_root.join(rel);
        let backup = std::fs::read(&abs).ok();
        snapshots.push((abs, backup));
    }

    let mut cmd = std::process::Command::new("git");
    cmd.args(["apply", "--3way", "--whitespace=nowarn", "-"])
        .current_dir(parent_root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(HarnessError::Io)?;
    let stdin = child.stdin.take();
    let (apply_out, write_res) = std::thread::scope(|s| {
        let writer = stdin.map(|mut pipe| {
            s.spawn(move || -> std::io::Result<()> {
                use std::io::Write;
                pipe.write_all(diff_bytes)?;
                pipe.flush()?;
                Ok(())
            })
        });
        let output = child.wait_with_output();
        let write_result = match writer {
            Some(handle) => match handle.join() {
                Ok(res) => res,
                Err(_) => Err(std::io::Error::other(
                    "git apply stdin writer thread panicked",
                )),
            },
            None => Ok(()),
        };
        (output, write_result)
    });
    let apply_out = apply_out.map_err(HarnessError::Io)?;
    if apply_out.status.success() {
        write_res.map_err(HarnessError::Io)?;
        return Ok(());
    }

    // Roll back any conflict markers or unmerged index state so failed merges never leave dirty state.
    if !tracked_paths.is_empty() {
        let mut reset_cmd = std::process::Command::new("git");
        reset_cmd.args(["reset", "--mixed", "--quiet", "--"]);
        for rel in tracked_paths {
            reset_cmd.arg(rel);
        }
        let _ = reset_cmd.current_dir(parent_root).output();
    }
    for (abs, backup) in snapshots {
        match backup {
            Some(bytes) => {
                if let Some(parent) = abs.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&abs, bytes);
            }
            None => {
                let _ = std::fs::remove_file(&abs);
            }
        }
    }

    let stderr = String::from_utf8_lossy(&apply_out.stderr);
    let stdout = String::from_utf8_lossy(&apply_out.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(HarnessError::Agent(format!(
        "worktree 3-way merge conflict: {detail}"
    )))
}

fn summarize_workspace_context(sandbox: &WorkspaceSandbox) -> String {
    let mut parts = vec![format!("Root: {}", sandbox.root().display())];
    if let Ok(status) = git_status(sandbox)
        && status.is_git_repo
    {
        if let Some(branch) = status.branch.as_deref().filter(|b| !b.is_empty()) {
            parts.push(format!("Git branch: {branch}"));
        }
        parts.push(format!(
            "Git status: {} staged, {} modified, {} untracked",
            status.staged.len(),
            status.unstaged.len(),
            status.untracked.len()
        ));
    }
    parts.join("\n")
}

fn inspect_worktree_changes(
    worktree_path: &std::path::Path,
    base_commit: Option<&str>,
) -> Option<String> {
    let sandbox = WorkspaceSandbox::new(worktree_path).ok()?;
    let status = git_status(&sandbox).ok()?;
    let committed_files = base_commit
        .map(|base| git_changed_files_against(worktree_path, &format!("{base}..HEAD")))
        .unwrap_or_default();
    let has_changes = !committed_files.is_empty()
        || !status.staged.is_empty()
        || !status.unstaged.is_empty()
        || !status.untracked.is_empty();
    if !has_changes {
        return None;
    }

    let mut lines = vec![format!(
        "Isolated Git worktree preserved at: {}",
        worktree_path.display()
    )];
    if !committed_files.is_empty() {
        lines.push(format!("Committed files: {}", committed_files.join(", ")));
    }
    if !status.staged.is_empty() {
        lines.push(format!("Staged files: {}", status.staged.join(", ")));
    }
    if !status.unstaged.is_empty() {
        lines.push(format!("Modified files: {}", status.unstaged.join(", ")));
    }
    if !status.untracked.is_empty() {
        lines.push(format!("Untracked files: {}", status.untracked.join(", ")));
    }
    if let Some(base) = base_commit {
        let (raw_diff, truncated) =
            git_diff_against_bounded(worktree_path, base, MAX_WORKTREE_DIFF_EXCERPT_BYTES);
        if !raw_diff.trim().is_empty() {
            lines.push(String::new());
            lines.push(raw_diff.trim_end().to_owned());
            if truncated {
                lines.push("... (diff truncated)".to_owned());
            }
        }
    } else if let Ok(diff) = git_diff_bounded(&sandbox, MAX_WORKTREE_DIFF_EXCERPT_BYTES)
        && !diff.raw_diff.trim().is_empty()
    {
        lines.push(String::new());
        lines.push(diff.raw_diff.trim_end().to_owned());
        if diff.truncated {
            lines.push("... (diff truncated)".to_owned());
        }
    }
    Some(lines.join("\n"))
}

fn collect_profile_tools(profile: &AgentRuntimeProfile) -> Vec<String> {
    let mut set = BTreeSet::new();
    for plugin in &profile.plugins {
        for tool in &plugin.tools {
            set.insert(tool.clone());
        }
    }
    set.into_iter().collect()
}

/// Derives a child `AgentRuntimeProfile` that preserves the parent's `system_instructions`
/// and `cache_key_prefix` byte-identically so child turns can hit the parent's KV prefix cache.
fn derive_child_profile(
    parent: &AgentRuntimeProfile,
    subagent_id: &str,
    effective_scope: &DelegationScope,
) -> AgentRuntimeProfile {
    let allowed: BTreeSet<&str> = effective_scope
        .allowed_tools
        .iter()
        .map(String::as_str)
        .collect();
    let mut child = parent.clone();
    child.profile_id = format!("lilia.profile.subagent.{subagent_id}");
    for plugin in &mut child.plugins {
        plugin.tools.retain(|tool| allowed.contains(tool.as_str()));
    }
    child.plugins.retain(|plugin| !plugin.tools.is_empty());
    child
        .context
        .provider_ids
        .retain(|id| id != TASK_CONTEXT_PROVIDER_ID);
    child
}

fn summarize_parent_messages(messages: &[AgentMessage]) -> String {
    messages
        .iter()
        .rev()
        .filter(|m| matches!(m.role, AgentRole::User | AgentRole::Assistant))
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|m| {
            let role = match m.role {
                AgentRole::User => "User",
                AgentRole::Assistant => "Assistant",
                _ => "Context",
            };
            format!("- {role}: {}", truncate_summary(&m.content, 160))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn truncate_summary(text: &str, max_chars: usize) -> String {
    let single: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= max_chars {
        return single;
    }
    let prefix: String = single.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use mutsuki_agent_contracts::{AgentEventMeta, SubAgentStatusUpdate};

    use super::*;

    #[test]
    fn subagent_tree_projects_status_updates_and_event_counts() {
        let mut e1 = AgentEventEnvelope {
            session_id: "s1".into(),
            sequence: 1,
            meta: AgentEventMeta::new("ev-1", "subagent queued"),
            event: AgentEvent::SubAgentStatus {
                turn_id: "t1".into(),
                status: SubAgentStatusUpdate {
                    child_run_id: "child-a".into(),
                    status: SubAgentRunStatus::Queued,
                    summary: "queued reviewer".into(),
                    details: None,
                },
            },
        };
        e1.meta.parent_event_id = Some("ev-parent-1".into());

        let e2 = AgentEventEnvelope {
            session_id: "s1".into(),
            sequence: 2,
            meta: AgentEventMeta::new("ev-2", "subagent completed"),
            event: AgentEvent::SubAgentStatus {
                turn_id: "t1".into(),
                status: SubAgentStatusUpdate {
                    child_run_id: "child-a".into(),
                    status: SubAgentRunStatus::Completed,
                    summary: "review complete".into(),
                    details: None,
                },
            },
        };

        let mut e3 = AgentEventEnvelope {
            session_id: "s1".into(),
            sequence: 3,
            meta: AgentEventMeta::new("ev-3", "subagent running"),
            event: AgentEvent::SubAgentStatus {
                turn_id: "t1".into(),
                status: SubAgentStatusUpdate {
                    child_run_id: "child-b".into(),
                    status: SubAgentRunStatus::Running,
                    summary: "indexing symbols".into(),
                    details: None,
                },
            },
        };
        e3.meta.parent_event_id = Some("ev-parent-2".into());

        let tree = project_subagent_tree(&[e1, e2, e3]);
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].subagent_id, "child-a");
        assert_eq!(tree[0].parent_event_id.as_deref(), Some("ev-parent-1"));
        assert_eq!(tree[0].status, SubAgentRunStatus::Completed);
        assert_eq!(tree[0].summary, "review complete");
        assert_eq!(tree[0].event_count, 2);

        assert_eq!(tree[1].subagent_id, "child-b");
        assert_eq!(tree[1].status, SubAgentRunStatus::Running);
        assert_eq!(tree[1].event_count, 1);
    }

    #[test]
    fn delegation_policy_intersection_enforces_stricter_bounds() {
        let parent_budget = DelegationBudget {
            max_context_tokens: Some(16_000),
            max_total_tokens: Some(40_000),
            max_cost_microunits: Some(2_000),
            deadline_unix_ms: Some(10_000),
            max_child_steps: Some(8),
        };
        let child_budget = DelegationBudget {
            max_context_tokens: Some(32_000),
            max_total_tokens: Some(10_000),
            max_cost_microunits: None,
            deadline_unix_ms: Some(12_000),
            max_child_steps: Some(4),
        };
        let parent_scope = DelegationScope {
            allowed_tools: vec!["workspace.read_file".into(), "coding.git_status".into()],
            allowed_permissions: vec!["read".into()],
            inherit_conversation: true,
            inherit_knowledge: false,
        };
        let requested_scope = DelegationScope {
            allowed_tools: vec!["coding.git_status".into(), "terminal.exec".into()],
            allowed_permissions: vec!["read".into(), "process".into()],
            inherit_conversation: true,
            inherit_knowledge: true,
        };

        let (budget, scope) = intersect_delegation_policy(
            &parent_budget,
            &child_budget,
            &parent_scope,
            &requested_scope,
        );
        assert_eq!(budget.max_context_tokens, Some(16_000));
        assert_eq!(budget.max_total_tokens, Some(10_000));
        assert_eq!(budget.max_cost_microunits, Some(2_000));
        assert_eq!(budget.deadline_unix_ms, Some(10_000));
        assert_eq!(budget.max_child_steps, Some(4));

        assert_eq!(scope.allowed_tools, vec!["coding.git_status"]);
        assert_eq!(scope.allowed_permissions, vec!["read"]);
        assert!(scope.inherit_conversation);
        assert!(!scope.inherit_knowledge);
    }

    #[test]
    fn discover_custom_agents_parses_frontmatter_and_priority() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let ws = temp.path().join("workspace");
        std::fs::create_dir_all(home.join("agents")).expect("home agents dir");
        std::fs::create_dir_all(ws.join(".claude").join("agents")).expect("claude agents dir");
        std::fs::create_dir_all(ws.join(".lilia").join("agents")).expect("lilia agents dir");

        std::fs::write(
            home.join("agents").join("reviewer.md"),
            "---\nname: reviewer\ntools: workspace.read_file\n---\nHome reviewer prompt",
        )
        .expect("write home reviewer");
        std::fs::write(
            ws.join(".claude").join("agents").join("reviewer.md"),
            "---\nname: reviewer\ndescription: Security auditor\ntools: workspace.read_file, coding.git_diff\ndisplay-name: \"代码审查\"\nmodel: claude-sonnet-4-6\nmax_steps: 4\npermissionMode: readOnly\n---\nFocus on security and edge cases.",
        )
        .expect("write claude reviewer");
        std::fs::write(
            ws.join(".lilia").join("agents").join("builder.md"),
            "---\ntools:\n  - workspace.read_file\n  - terminal.exec\n---\nBuild and test changes.",
        )
        .expect("write lilia builder");

        let defs = discover_custom_agents(Some(&home), None, Some(&ws));
        assert_eq!(defs.len(), 2);
        let reviewer = defs
            .iter()
            .find(|d| d.name == "reviewer")
            .expect("reviewer");
        assert_eq!(reviewer.description.as_deref(), Some("Security auditor"));
        assert_eq!(
            reviewer.allowed_tools,
            vec!["workspace.read_file", "coding.git_diff"]
        );
        assert_eq!(reviewer.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(reviewer.max_steps, Some(4));
        assert_eq!(reviewer.display_name.as_deref(), Some("代码审查"));
        assert_eq!(reviewer.permission_mode.as_deref(), Some("readOnly"));
        assert_eq!(reviewer.system_prompt, "Focus on security and edge cases.");

        let builder = defs.iter().find(|d| d.name == "builder").expect("builder");
        assert_eq!(
            builder.allowed_tools,
            vec!["workspace.read_file", "terminal.exec"]
        );
        assert_eq!(builder.system_prompt, "Build and test changes.");
    }

    #[test]
    fn changed_files_have_the_names_they_have_on_the_disk() {
        let repo = tempfile::tempdir().expect("tempdir");
        let run_git = |args: &[&str]| {
            let identity = ["-c", "user.name=Test", "-c", "user.email=test@lilia.local"];
            let mut git = std::process::Command::new("git");
            let git = git.args(identity).args(args).current_dir(repo.path());
            assert!(git.output().expect("run git").status.success(), "{args:?}");
        };
        let path = |name: &str| repo.path().join(name);
        std::fs::write(path("old name.txt"), "one\ntwo\nthree\n").expect("write");
        std::fs::write(path("中文.txt"), "old\n").expect("write");
        run_git(&["init"]);
        run_git(&["add", "-A"]);
        run_git(&["commit", "-m", "base"]);
        std::fs::rename(path("old name.txt"), path("new name.txt")).expect("rename");
        std::fs::write(path("中文.txt"), "new\n").expect("write");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-m", "work"]);
        assert_eq!(
            git_changed_files_against(repo.path(), "HEAD~1..HEAD"),
            ["new name.txt", "old name.txt", "中文.txt"]
        );
    }

    #[test]
    fn three_way_apply_merges_disjoint_parent_edits_and_rolls_back_conflicts() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "test@lilia.local"]);
        run_git(&["config", "user.name", "Test"]);
        let file = repo.join("notes.txt");
        std::fs::write(
            &file,
            "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\n",
        )
        .expect("write base");
        run_git(&["add", "notes.txt"]);
        run_git(&["commit", "-m", "base"]);

        // Create child diff changing line9 while parent advances and changes line1 cleanly.
        std::fs::write(
            &file,
            "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9-child\n",
        )
        .expect("write child");
        let child_diff = run_git(&["diff", "--binary", "HEAD"]);
        run_git(&["checkout", "--", "notes.txt"]);
        std::fs::write(
            &file,
            "line1-parent\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\n",
        )
        .expect("write parent");
        run_git(&["add", "notes.txt"]);
        run_git(&["commit", "-m", "parent edit"]);

        run_git_apply_3way_safe(&repo, &child_diff, &[String::from("notes.txt")])
            .expect("disjoint 3-way merge should succeed");
        let merged = std::fs::read_to_string(&file).expect("read merged");
        assert!(merged.contains("line1-parent"));
        assert!(merged.contains("line9-child"));

        // Now test conflicting edit on line1 -> should error and leave parent intact without markers.
        run_git(&["checkout", "--", "notes.txt"]);
        std::fs::write(
            &file,
            "line1-parent\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\n",
        )
        .expect("reset parent");
        let conflict_diff = {
            std::fs::write(
                &file,
                "line1-child\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\n",
            )
            .expect("write conflict");
            let d = run_git(&["diff", "--binary", "HEAD"]);
            std::fs::write(
                &file,
                "line1-parent-changed\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\n",
            )
            .expect("write parent conflict");
            d
        };
        let err = run_git_apply_3way_safe(&repo, &conflict_diff, &[String::from("notes.txt")])
            .expect_err("overlapping conflict should fail");
        assert!(err.to_string().contains("conflict"));
        let preserved = std::fs::read_to_string(&file).expect("read after rollback");
        assert!(preserved.starts_with("line1-parent-changed"));
        assert!(!preserved.contains("<<<<<<<"));
    }
}
