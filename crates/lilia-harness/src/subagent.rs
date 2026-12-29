use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use lilia_contracts::{SubagentContinueRefusal, SubagentEndCause};
use lilia_platform::git_read::{PLAIN_PATCH, READABLE_OUTPUT, read_only_git};
use lilia_plugin_coding::{
    GitWorktreeCreated, git_checked_out_submodules, git_diff_bounded, git_status, git_worktree_add,
    git_worktree_add_at, git_worktree_list, git_worktree_remove,
};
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
    AgentModelGenerateRequest, AgentModelGenerateResult, AgentPermissionMode, AgentResult,
    AgentRole, AgentRuntimeProfile, AgentSession, AgentSessionAppendRequest,
    AgentSessionCreateRequest, AgentSessionGetRequest, AgentToolApproval, AgentToolDescriptor,
    AgentToolExecuteRequest, AgentToolListRequest, AgentToolResultMetadata, AgentUsage,
    CONTEXT_SOURCE_PROVIDER, ContextInjectionPlacement, DelegationBudget, DelegationScope,
    PermissionDecision, PermissionDecisionKind, PermissionRequest, SubAgentRunStatus,
    SubAgentStatusUpdate, ToolSideEffect, ToolTargetPayloadMode,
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
use crate::agent_catalog::AgentCatalog;
use crate::answered_by::{AnsweredBy, AnsweringModels};
use crate::checkpoint::WorkspaceCheckpointStore;
use crate::context_cache::LiliaContextPrefixOrder;
use crate::conversation_bridge::{now_unix_ms, stopped};
use crate::conversation_stops::StopWatch;
use crate::engine::{
    ConversationModelSettingsRegistry, PromptResolver, ReasoningEffort, ScannedSession,
    SessionScan, resolve_conversation_id_for_session,
};
use crate::extension_sources::ExtensionSources;
use crate::mcp_directories::{McpDirectories, McpUser};
use crate::mode::{LiliaMode, builtin_profile_id};
use crate::permission_mode::{
    LiliaPermissionMode, PermissionModeRegistry, extract_command_and_paths_from_args,
    is_safe_bypass_command, runs_shell_command,
};
use crate::plan_mode::PLAN_PROFILE_SUFFIX;
use crate::profile_store::shortened_display_name;
use crate::session_store::{history_error, storage_error};
use crate::subagent_run::{
    DefinitionSource, EndedRun, NamedSubagent, RunEnd, SUBAGENT_RUN_META, ScannedSubagents,
    SubagentLog, SubagentOverview, SubagentProgress, SubagentRun, cause_in, delivered, details_of,
    goes_on_from, telling_role, tells_result,
};
use lilia_storage::SqliteProductStore;

pub const SUBAGENT_PLUGIN_ID: &str = "lilia.plugin.subagent";
pub const SUBAGENT_RUNNER_ID: &str = "lilia.plugin.subagent.runner";
pub const SUBAGENT_TOOL_PROTOCOL: &str = "lilia.subagent.tool/execute@1";
pub const SUBAGENT_SPAWN_TOOL_NAME: &str = "subagent.spawn";
pub const SUBAGENT_LIST_TOOL_NAME: &str = "subagent.list";
pub const SUBAGENT_CANCEL_TOOL_NAME: &str = "subagent.cancel";
pub const SUBAGENT_WAIT_TOOL_NAME: &str = "subagent.wait";
pub const SUBAGENT_SEND_MESSAGE_TOOL_NAME: &str = "subagent.send_message";

pub(crate) const DEFAULT_SUBAGENT_MAX_STEPS: u32 = 24;
const MAX_SUBAGENT_STEPS: u32 = 100;
const MAX_SUBAGENT_TOTAL_TOKENS: u64 = 4_000_000;
const DEFAULT_SUBAGENT_WAIT_SECS: u64 = 60;
/// `subagent.wait` holds the shared subagent runner, so long waits are split into several calls.
const MAX_SUBAGENT_WAIT_SECS: u64 = 120;
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(200);
const MAX_PARALLEL_SUBAGENTS: usize = 8;
pub(crate) const CHILD_SESSION_PREFIX: &str = "sess-subagent-";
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

    /// A session that works in the directory `is_wanted` accepts.
    pub(crate) fn session_in(&self, is_wanted: impl Fn(&Path) -> bool) -> Option<String> {
        let overrides = self.overrides.read().ok()?;
        overrides
            .iter()
            .find(|(_, path)| is_wanted(path))
            .map(|(session, _)| session.clone())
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
    /// What the user calls the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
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
    pub title: Option<String>,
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

impl CustomAgentDefinition {
    pub(crate) fn is_read_only(&self) -> bool {
        let mode = self.permission_mode.as_deref().unwrap_or_default();
        matches!(
            mode.trim().to_ascii_lowercase().as_str(),
            "plan" | "readonly" | "read_only" | "read-only" | "dontask"
        )
    }

    /// `None` if it uses that of the conversation.
    pub(crate) fn own_model(&self) -> Option<&str> {
        let model = self.model.as_deref().map(str::trim)?;
        (!model.is_empty() && !model.eq_ignore_ascii_case("inherit")).then_some(model)
    }

    pub(crate) fn own_max_steps(&self) -> u32 {
        let steps = self.max_steps.unwrap_or(DEFAULT_SUBAGENT_MAX_STEPS);
        steps.min(MAX_SUBAGENT_STEPS)
    }
}

/// The definitions in the Markdown files of `directory`, by file. `Err` has a file that holds none.
pub(crate) fn definitions_in(directory: &Path) -> Vec<Result<CustomAgentDefinition, PathBuf>> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let is_markdown = |path: &Path| {
        let extension = path.extension().and_then(|extension| extension.to_str());
        path.is_file() && extension.is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| is_markdown(path))
        .collect();
    paths.sort();
    let read = |path: PathBuf| {
        let raw = std::fs::read_to_string(&path).ok();
        raw.and_then(|raw| parse_custom_agent_markdown(&path, &raw))
            .ok_or(path)
    };
    paths.into_iter().map(read).collect()
}

/// Where the agents of the user are. A later directory wins over an earlier one.
pub(crate) fn agent_directories(
    lilia_home: Option<&Path>,
    user_home: Option<&Path>,
) -> Vec<PathBuf> {
    let own = lilia_home.map(|home| home.join("agents"));
    let of_user = user_home.map(|home| home.join(".claude").join("agents"));
    own.into_iter().chain(of_user).collect()
}

/// Like [`agent_directories`], of a project. They win over those of the user.
pub(crate) fn project_agent_directories(workspace: &Path) -> [PathBuf; 2] {
    [".claude", ".lilia"].map(|name| workspace.join(name).join("agents"))
}

/// Discovers custom Markdown agent definitions under `$LILIA_HOME/agents/`, `~/.claude/agents/`,
/// `<workspace>/.claude/agents/`, and `<workspace>/.lilia/agents/`.
pub fn discover_custom_agents(
    lilia_home: Option<&Path>,
    user_home: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Vec<CustomAgentDefinition> {
    let of_project = workspace_root.map(project_agent_directories);
    let by_key: BTreeMap<String, CustomAgentDefinition> = agent_directories(lilia_home, user_home)
        .iter()
        .chain(of_project.iter().flatten())
        .flat_map(|directory| definitions_in(directory))
        .flatten()
        .map(|agent| (agent.name.to_ascii_lowercase(), agent))
        .collect();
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
    /// Why it did not finish, if that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_cause: Option<SubagentEndCause>,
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
            node.end_cause = cause_in(status.details.as_ref());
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
                end_cause: cause_in(status.details.as_ref()),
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

const TITLE_DESCRIPTION: &str = "What the task is, in a few words of the user's language. The user sees it in the list of subagents.";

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
                    "title": { "type": "string", "description": TITLE_DESCRIPTION },
                    "role": { "type": "string", "description": "Specialist role: built-in (`explorer`, `researcher`, `reviewer`, `verifier`, `architect`, `implementer`) or custom agent name from .claude/agents/*.md or .lilia/agents/*.md" },
                    "tasks": {
                        "type": "array",
                        "description": "List of child tasks to execute concurrently in parallel mode",
                        "items": {
                            "type": "object",
                            "required": ["prompt"],
                            "properties": {
                                "prompt": { "type": "string" },
                                "title": { "type": "string", "description": TITLE_DESCRIPTION },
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
    end_cause: Option<SubagentEndCause>,
    parent_event_id: Option<String>,
    event_count: usize,
    progress: SubagentProgress,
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
        is_open(&self.record.status)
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
    end_cause: Option<SubagentEndCause>,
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

pub(crate) fn role_in_title(title: &str) -> Option<&str> {
    title.strip_prefix("Subagent (")?.strip_suffix(')')
}

/// Which model a subagent was started with, by its log. Applies where the log does not say what
/// answered.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
            let role = session.title.as_deref().and_then(role_in_title);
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
    /// Its subagent works in it, so nobody may look at it, merge it or remove it yet.
    #[serde(skip)]
    is_in_use: bool,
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
    start_worker: RwLock<StartWorker>,
    /// How far the subagents that do not work got, by id, for those whose log was read.
    ended: Mutex<HashMap<String, EndedRun>>,
}

/// Starts a thread for a subagent in the background.
type StartWorker = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + Sync>;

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

/// What a subagent did before it starts.
#[derive(Clone, Default)]
struct Earlier {
    messages: Vec<AgentMessage>,
    /// Set if the same subagent goes on in its own log, where the messages are.
    run: Option<SubagentRun>,
    /// The workspace of its worktree. A deleted conversation has none any more.
    sandbox: Option<WorkspaceSandbox>,
    /// Asked once the subagent can be cancelled, because a stop before that does not reach it.
    stop: Option<StopWatch>,
}

struct ChildEnd {
    status: SubAgentRunStatus,
    cause: Option<SubagentEndCause>,
    summary: String,
    output: String,
}

impl ChildEnd {
    fn failed(cause: SubagentEndCause, summary: impl Into<String>) -> Self {
        Self {
            status: SubAgentRunStatus::Failed,
            cause: Some(cause),
            summary: summary.into(),
            output: String::new(),
        }
    }

    fn cancelled() -> Self {
        Self {
            status: SubAgentRunStatus::Cancelled,
            ..Self::failed(SubagentEndCause::Stopped, "Cancelled by request")
        }
    }
}

fn role_of(spec: &SubagentTaskSpec) -> &str {
    let role = spec.role.as_deref().map(str::trim);
    role.filter(|role| !role.is_empty()).unwrap_or(DEFAULT_ROLE)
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

pub(crate) fn is_for_subagents(tool: &str) -> bool {
    !tool.starts_with("subagent.")
        && !tool.starts_with("task.")
        && !TASK_WRITE_TOOLS.contains(&tool)
        && tool != crate::todo::TODO_WRITE_TOOL_NAME
}

fn is_open(status: &SubAgentRunStatus) -> bool {
    matches!(
        status,
        SubAgentRunStatus::Queued | SubAgentRunStatus::Running
    )
}

/// How a subagent ended that no program works on any more, `log` being what it left.
fn end_found_in(
    subagent_id: &str,
    log: Option<&SubagentLog>,
    parent_turn_id: Option<String>,
) -> PendingParentStatus {
    let run = log.and_then(|log| log.run.as_ref());
    let interrupted = SubagentEndCause::Interrupted;
    let (status, summary, end_cause) = match log {
        Some(SubagentLog {
            answer: Some(answer),
            ..
        }) => (SubAgentRunStatus::Completed, answer.summary.clone(), None),
        Some(SubagentLog { end: Some(end), .. }) => {
            let status = match end.cause {
                SubagentEndCause::Stopped => SubAgentRunStatus::Cancelled,
                _ => SubAgentRunStatus::Failed,
            };
            (status, end.summary.clone(), Some(end.cause))
        }
        Some(_) => (
            SubAgentRunStatus::Failed,
            interrupted.user_message().to_owned(),
            Some(interrupted),
        ),
        None => (SubAgentRunStatus::Failed, lost_log(), Some(interrupted)),
    };
    PendingParentStatus {
        parent_turn_id,
        parent_event_id: run.and_then(|run| run.parent_call.clone()),
        child_run_id: subagent_id.to_owned(),
        status,
        summary,
        end_cause,
        at_ms: log
            .and_then(|log| log.last_event_ms)
            .unwrap_or_else(now_unix_ms),
    }
}

pub(crate) fn child_session_id(subagent_id: &str) -> String {
    format!("{CHILD_SESSION_PREFIX}{subagent_id}")
}

/// Without them, a model that is asked again refuses the results of its tool calls.
fn note_calls_and_reasoning(generated: &mut AgentModelGenerateResult) {
    let mut metadata = match generated.message.metadata.take() {
        Some(Value::Object(metadata)) => metadata,
        _ => serde_json::Map::new(),
    };
    let reasoning = generated.reasoning.as_deref();
    if let Some(reasoning) = reasoning.filter(|reasoning| !reasoning.is_empty()) {
        metadata
            .entry("reasoning_content")
            .or_insert_with(|| json!(reasoning));
    }
    if !generated.tool_calls.is_empty() {
        metadata.insert("tool_calls".into(), json!(generated.tool_calls));
    }
    generated.message.metadata = (!metadata.is_empty()).then_some(Value::Object(metadata));
}

/// The code of a result that stands for one that is missing.
pub(crate) const INTERRUPTED_CALL: &str = "agent.interrupted";

/// Gives every call one result, also those that were open when the sub-agent was stopped, so that a
/// model accepts its messages when it goes on.
fn with_open_calls_answered(messages: &[AgentMessage]) -> Vec<AgentMessage> {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let mut answered = Vec::with_capacity(messages.len());
    let mut open: Vec<(String, Option<String>)> = Vec::new();
    let answer = |open: &mut Vec<(String, Option<String>)>, answered: &mut Vec<AgentMessage>| {
        for (call_id, name) in open.drain(..) {
            let error = AgentError::new(INTERRUPTED_CALL, "stopped before a result was stored");
            answered.push(AgentMessage {
                role: AgentRole::Tool,
                content: serde_json::to_string(&error).unwrap_or_default(),
                name,
                metadata: serde_json::to_value(AgentToolResultMetadata {
                    call_id,
                    output_ref: None,
                    is_error: true,
                    error: Some(error),
                })
                .ok(),
                parts: Vec::new(),
            });
        }
    };
    for message in messages {
        if message.role == AgentRole::Tool {
            let result = message.metadata.as_ref();
            let result = result.and_then(|metadata| metadata["call_id"].as_str());
            let Some(at) = open.iter().position(|(id, _)| Some(id.as_str()) == result) else {
                continue;
            };
            open.remove(at);
        } else {
            answer(&mut open, &mut answered);
        }
        answered.push(message.clone());
        if message.role == AgentRole::Assistant {
            let calls = message.metadata.as_ref();
            let calls = calls.and_then(|metadata| metadata["tool_calls"].as_array());
            open.extend(
                calls
                    .into_iter()
                    .flatten()
                    .filter_map(|call| Some((text(&call["call_id"])?, text(&call["name"])))),
            );
        }
    }
    answer(&mut open, &mut answered);
    answered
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
        role: role_of(spec).to_owned(),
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
    run: &'a SubagentRun,
    earlier: &'a Earlier,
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
            start_worker: RwLock::new(Arc::new(|work| {
                let thread = std::thread::Builder::new().name("lilia-subagent".into());
                thread.spawn(work).map(drop)
            })),
            ended: Mutex::default(),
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

    #[cfg(test)]
    pub(crate) fn set_start_worker(
        &self,
        start: impl Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + Sync + 'static,
    ) {
        *self.start_worker.write().unwrap() = Arc::new(start);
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

    pub(crate) fn agent_catalog(&self, project: Option<&Path>) -> AgentCatalog {
        let profile = builtin_profile_id(LiliaMode::Standard);
        let profile = self.agent_loop.profile(&profile).ok().flatten();
        let mut tools = profile
            .as_ref()
            .map(collect_profile_tools)
            .unwrap_or_default();
        tools.retain(|tool| is_for_subagents(tool));
        let Some(sources) = &self.extensions else {
            return AgentCatalog::default();
        };
        let user_home = sources.user_home.as_deref();
        AgentCatalog::read(&sources.lilia_home, user_home, project, &tools)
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
                    end_cause: entry.end_cause,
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

    /// Changes which worktrees are known, for later starts of the program too.
    fn change_worktrees(
        &self,
        change: impl FnOnce(&mut BTreeMap<String, PreservedSubagentWorktree>),
    ) -> Result<(), HarnessError> {
        let mut worktrees = self
            .preserved_worktrees
            .lock()
            .map_err(|_| HarnessError::Runtime("worktree index lock poisoned".into()))?;
        change(&mut worktrees);
        match self.lilia_home() {
            Some(home) => save_worktree_index(home, &worktrees),
            None => Ok(()),
        }
    }

    fn preserved_worktree(&self, subagent_id: &str) -> Option<PreservedSubagentWorktree> {
        let worktrees = self.preserved_worktrees.lock().ok()?;
        let worktree = worktrees.get(subagent_id)?;
        (!worktree.is_in_use).then(|| worktree.clone())
    }

    fn create_worktree(
        &self,
        subagent_id: &str,
        parent_sandbox: &WorkspaceSandbox,
    ) -> Result<GitWorktreeCreated, HarnessError> {
        let root = match self.lilia_home() {
            Some(home) => home.join("worktrees"),
            None => std::env::temp_dir().join("lilia-worktrees"),
        };
        std::fs::create_dir_all(&root)?;
        let _guard = self
            .worktree_git_lock
            .lock()
            .map_err(|_| HarnessError::Runtime("subagent worktree git mutex poisoned".into()))?;
        git_worktree_add(parent_sandbox, &root.join(subagent_id), None).map_err(|err| {
            HarnessError::Agent(format!(
                "failed creating isolated git worktree for subagent `{subagent_id}`: {err}"
            ))
        })
    }

    /// Takes the worktree of an earlier run for the next one.
    fn claim_worktree(&self, subagent_id: &str) -> Option<PreservedSubagentWorktree> {
        let mut worktrees = self.preserved_worktrees.lock().ok()?;
        let worktree = worktrees.get_mut(subagent_id)?;
        if worktree.is_in_use || !worktree.worktree_path.join(".git").exists() {
            return None;
        }
        worktree.is_in_use = true;
        Some(worktree.clone())
    }

    /// Makes the worktree of an earlier run again, which was removed because nothing was changed in
    /// it, and claims it. Returns whether it is there.
    fn remake_worktree(
        &self,
        parent_session_id: &str,
        sandbox: Option<&WorkspaceSandbox>,
        subagent_id: &str,
        run: &SubagentRun,
    ) -> bool {
        let (Some(sandbox), Some(path), Some(commit)) = (sandbox, &run.worktree, &run.base_commit)
        else {
            return false;
        };
        {
            let _guard = self.worktree_git_lock.lock();
            if !is_worktree_at(sandbox, path, commit)
                && git_worktree_add_at(sandbox, path, commit).is_err()
            {
                return false;
            }
        }
        let _ = self.change_worktrees(|worktrees| {
            worktrees.insert(
                subagent_id.to_owned(),
                PreservedSubagentWorktree {
                    parent_session_id: parent_session_id.to_owned(),
                    worktree_path: path.clone(),
                    base_commit: Some(commit.clone()),
                    is_in_use: true,
                },
            );
        });
        true
    }

    fn release_worktree(&self, subagent_id: &str) {
        if let Ok(mut worktrees) = self.preserved_worktrees.lock()
            && let Some(worktree) = worktrees.get_mut(subagent_id)
        {
            worktree.is_in_use = false;
        }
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
    /// the subagent whatever comes after that turn. It is never allowed more than `at_most`.
    fn note_limits_of_child(
        &self,
        parent_session_id: &str,
        child_session_id: &str,
        at_most: Option<LiliaPermissionMode>,
    ) {
        if let Some(modes) = &self.permission_modes
            && let Some(conversation) = self.conversation_of(parent_session_id)
        {
            modes.note_subagent(child_session_id, &conversation, at_most);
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
        // The result of one that just ended may not be there yet.
        let is_started = self.background.lock().is_ok_and(|runs| {
            let mut told = runs.running.values();
            told.any(|told| told.owner == conversation.as_str())
        });
        if is_started {
            return true;
        }
        self.entries.lock().is_ok_and(|entries| {
            let mut entries = entries.values();
            entries.any(|entry| entry.owner == conversation.as_str() && entry.is_active())
        })
    }

    /// Takes the finished background results that are for the turn of `parent_session_id`, waiting
    /// up to `timeout` until nothing (of `ids`) runs. What an earlier turn started that the
    /// conversation has no more is left where it is.
    pub(crate) fn wait_background(
        &self,
        parent_session_id: &str,
        ids: &[String],
        timeout: Option<Duration>,
        is_cancelled: &dyn Fn() -> bool,
    ) -> (Vec<SubagentRunOutcome>, Vec<String>) {
        let turns = self.turns_of(parent_session_id);
        let deadline = timeout.map(|limit| Instant::now() + limit);
        let is_asked = |id: &str| ids.is_empty() || ids.iter().any(|item| item.trim() == id);
        let mut started_here: HashMap<String, bool> = HashMap::new();
        let Ok(mut guard) = self.background.lock() else {
            return (Vec::new(), Vec::new());
        };
        loop {
            let of_turns = guard.running.iter().filter(|(_, told)| **told == turns);
            let finished = guard.finished.get(&turns).into_iter().flatten();
            let unknown: Vec<String> = of_turns
                .map(|(id, _)| id)
                .chain(finished.map(|run| &run.subagent_id))
                .filter(|id| is_asked(id) && !started_here.contains_key(*id))
                .cloned()
                .collect();
            if !unknown.is_empty() {
                drop(guard);
                for id in unknown {
                    let is_here = self.is_started_in(parent_session_id, &id);
                    started_here.insert(id, is_here);
                }
                guard = match self.background.lock() {
                    Ok(guard) => guard,
                    Err(_) => return (Vec::new(), Vec::new()),
                };
                continue;
            }
            let wanted = |id: &str| started_here.get(id) == Some(&true);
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
        let log = self.sessions.get(AgentSessionGetRequest {
            session_id: child_session_id,
        });
        let transcript = match log {
            Ok(session) => session.messages,
            // It ended before it began.
            Err(err) if err.code == "agent.not_found" => Vec::new(),
            Err(err) => return Err(history_error(err)),
        };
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
        let plan = self.plan_spawn(parent_session_id, parent_permission_mode, &request)?;
        let ids: Vec<String> = plan
            .task_specs
            .iter()
            .map(|_| self.next_subagent_id(parent_session_id))
            .collect();
        let earlier = Earlier {
            messages: prior_messages.to_vec(),
            ..Earlier::default()
        };
        self.start_in_background(parent_session_id, parent_call_id, plan, &ids, earlier)?;
        Ok(ids)
    }

    fn start_in_background(
        self: &Arc<Self>,
        parent_session_id: &str,
        parent_call_id: Option<&str>,
        plan: SpawnPlan,
        ids: &[String],
        earlier: Earlier,
    ) -> Result<(), HarnessError> {
        let plan = Arc::new(plan);
        let earlier = Arc::new(earlier);
        let turns = self.turns_of(parent_session_id);
        let is_parallel = plan.task_specs.len() > 1;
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
            for id in ids {
                guard.running.insert(id.clone(), turns.clone());
            }
        }
        // They count for the conversation, and can be stopped, before their threads run.
        for (id, spec) in ids.iter().zip(&plan.task_specs) {
            self.enter(
                id,
                (parent_session_id, None, parent_call_id),
                spec,
                turns.clone(),
            );
        }
        if earlier.stop.as_ref().is_some_and(StopWatch::is_stopped) {
            let stopped = self.mark_stopped(|id, _| ids.iter().any(|one| one == id))?;
            self.cancel_stopped(&stopped);
            self.end_stopped(parent_session_id, &stopped);
        }
        let start = self.start_worker.read();
        let start = start.map_or_else(
            |poisoned| Arc::clone(&poisoned.into_inner()),
            |it| Arc::clone(&it),
        );
        for (index, id) in ids.iter().enumerate() {
            let manager = Arc::clone(self);
            let shared = Arc::clone(&plan);
            let child = id.clone();
            let parent = parent_session_id.to_owned();
            let call = parent_call_id.map(str::to_owned);
            let earlier = Arc::clone(&earlier);
            let work = move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    manager.run_single_child(
                        &child,
                        &parent,
                        None,
                        call.as_deref(),
                        &shared,
                        &earlier,
                        is_parallel,
                        &shared.task_specs[index],
                    )
                }))
                .unwrap_or_else(|_| {
                    Err(HarnessError::Runtime(
                        "subagent worker thread panicked".into(),
                    ))
                });
                manager.end_in_background(
                    &child,
                    (&parent, call.as_deref()),
                    &shared,
                    index,
                    result,
                );
            };
            if let Err(error) = start(Box::new(work)) {
                self.forget_turn(id);
                let parent = (parent_session_id, parent_call_id);
                self.end_in_background(id, parent, &plan, index, Err(error.into()));
            }
        }
        Ok(())
    }

    fn end_in_background(
        &self,
        subagent_id: &str,
        (parent_session_id, parent_call_id): (&str, Option<&str>),
        plan: &SpawnPlan,
        index: usize,
        result: Result<SubagentRunOutcome, HarnessError>,
    ) {
        let outcome = result.unwrap_or_else(|err| {
            // It may not have come to the point where it takes over the one it claimed.
            self.release_worktree(subagent_id);
            let reason = err.to_string();
            if self.is_at_work(subagent_id) {
                self.fail_subagent_start(
                    subagent_id,
                    parent_session_id,
                    None,
                    parent_call_id,
                    &reason,
                    false,
                );
            }
            let spec = &plan.task_specs[index];
            failed_outcome(subagent_id.to_owned(), spec, &plan.budget, &reason)
        });
        let is_stopped = self.is_stopped(subagent_id);
        if let Ok(mut guard) = self.background.lock()
            && let Some(told) = guard.running.remove(subagent_id)
            && !is_stopped
        {
            guard.finished.entry(told).or_default().push(outcome);
        }
        self.background_changed.notify_all();
    }

    /// From now on the subagent is one of the conversation, which can stop it.
    fn enter(
        &self,
        subagent_id: &str,
        (parent_session_id, parent_turn_id, parent_call_id): (&str, Option<&str>, Option<&str>),
        spec: &SubagentTaskSpec,
        turns: TurnsOf,
    ) {
        let child_session_id = child_session_id(subagent_id);
        if let Ok(mut map) = self.parent_sessions.write() {
            map.insert(child_session_id.clone(), parent_session_id.to_owned());
        }
        let role = role_of(spec);
        let summary = format!("Queued {role} subagent");
        if let Ok(mut guard) = self.entries.lock() {
            guard.insert(
                subagent_id.to_owned(),
                ActiveSubagentEntry {
                    record: SubagentRecord {
                        subagent_id: subagent_id.to_owned(),
                        parent_session_id: parent_session_id.to_owned(),
                        child_session_id,
                        role: role.to_owned(),
                        status: SubAgentRunStatus::Queued,
                        summary: summary.clone(),
                    },
                    end_cause: None,
                    parent_event_id: parent_call_id.map(str::to_owned),
                    event_count: 1,
                    progress: SubagentProgress {
                        title: spec.title.clone(),
                        role: telling_role(role),
                        ..SubagentProgress::default()
                    },
                    cancel_flag: Arc::default(),
                    cancel_notify: Arc::default(),
                    active_tool_handle: None,
                    owner: turns.owner,
                    automation: turns.automation,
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
            subagent_id,
            SubAgentRunStatus::Queued,
            &summary,
            None,
        );
    }

    fn next_subagent_id(&self, parent_session_id: &str) -> String {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("sub-{seq}-{}", &Uuid::new_v4().simple().to_string()[..8]);
        self.note_child(parent_session_id, &child_session_id(&id), None);
        id
    }

    /// [`Self::forget_turn`] ends it.
    fn note_child(
        &self,
        parent_session_id: &str,
        child_session_id: &str,
        at_most: Option<LiliaPermissionMode>,
    ) {
        if let Some(hook) = &self.tool_hook {
            hook.on_spawn(child_session_id, parent_session_id);
        }
        self.note_limits_of_child(parent_session_id, child_session_id, at_most);
    }

    /// Lets a subagent of the user's that did not finish go on in its own log, in the background.
    /// It may do what both the turn that started it and `parent_session_id` now allow.
    pub(crate) fn continue_subagent(
        self: &Arc<Self>,
        parent_session_id: &str,
        subagent_id: &str,
        parent_permission_mode: AgentPermissionMode,
        stop: StopWatch,
    ) -> Result<(), HarnessError> {
        let child = child_session_id(subagent_id);
        let request = AgentSessionGetRequest {
            session_id: child.clone(),
        };
        let session = match self.sessions.get(request) {
            Ok(session) => session,
            Err(err) if err.code == "agent.not_found" => {
                return Err(SubagentContinueRefusal::NoRecord.into());
            }
            Err(err) => {
                return Err(match history_error(err) {
                    err if err.is_log_lost() => SubagentContinueRefusal::NoRecord.into(),
                    err => err,
                });
            }
        };
        let ended = EndedRun::of(&session);
        let agents = OnceCell::new();
        if let Some(refusal) = self.refusal(parent_session_id, subagent_id, &ended, &agents) {
            return Err(refusal.into());
        }
        let run = ended.run.ok_or(SubagentContinueRefusal::NoRecord)?;
        let messages = session.messages;
        let background = self.background.lock();
        if background.is_ok_and(|runs| runs.running.contains_key(subagent_id)) {
            return Err(SubagentContinueRefusal::AtWork.into());
        }
        let plan = self.plan_spawn(
            parent_session_id,
            parent_permission_mode,
            &SubagentSpawnRequest {
                tasks: vec![SubagentTaskSpec {
                    prompt: lilia_contracts::harness_subagent_continuation().to_owned(),
                    title: run.title.clone(),
                    role: Some(run.role.clone()),
                    max_steps: Some(run.max_steps),
                    max_total_tokens: run.max_total_tokens,
                    read_only: run.mode == LiliaPermissionMode::ReadOnly,
                    ..SubagentTaskSpec::default()
                }],
                ..SubagentSpawnRequest::default()
            },
        )?;
        let has_worktree = run.worktree.is_some();
        let has_room = self.background.lock().is_ok_and(|runs| {
            let owner = &run.owner;
            let active = runs.running.values().filter(|told| told.owner == *owner);
            active.count() < MAX_PARALLEL_SUBAGENTS
        });
        if !has_room {
            return Err(SubagentContinueRefusal::TooManyAtWork.into());
        }
        let sandbox = self.resolve_parent_workspace_sandbox(parent_session_id);
        let mut is_remade = false;
        if has_worktree && self.claim_worktree(subagent_id).is_none() {
            is_remade = ended.is_worktree_unchanged
                && self.remake_worktree(parent_session_id, sandbox.as_ref(), subagent_id, &run);
            if !is_remade {
                return Err(SubagentContinueRefusal::WorktreeGone.into());
            }
        }
        if stop.is_stopped() {
            self.release_worktree(subagent_id);
            if is_remade
                && let Some(sandbox) = &sandbox
                && let Some(worktree) = self.preserved_worktree(subagent_id)
            {
                self.remove_worktree(sandbox, subagent_id, &worktree)?;
            }
            return Err(stopped());
        }
        self.note_child(parent_session_id, &child, Some(run.mode));
        let parent_call = run.parent_call.clone();
        let earlier = Earlier {
            messages,
            run: Some(run),
            sandbox,
            stop: Some(stop),
        };
        let started = self.start_in_background(
            parent_session_id,
            parent_call.as_deref(),
            plan,
            &[subagent_id.to_owned()],
            earlier,
        );
        if started.is_err() && has_worktree {
            self.release_worktree(subagent_id);
        }
        started
    }

    /// Why a subagent that does not work cannot be continued. `agents` keeps what was read for the
    /// ones before it.
    fn refusal(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
        ended: &EndedRun,
        agents: &OnceCell<Vec<CustomAgentDefinition>>,
    ) -> Option<SubagentContinueRefusal> {
        let Some(run) = &ended.run else {
            return Some(SubagentContinueRefusal::NoRecord);
        };
        if run.owner != self.owner_of(parent_session_id) {
            return Some(SubagentContinueRefusal::OfOtherConversation);
        }
        if run.automation.is_some() {
            return Some(SubagentContinueRefusal::OfAutomation);
        }
        let is_defined = || {
            agents
                .get_or_init(|| self.discover_custom_agents(parent_session_id))
                .iter()
                .any(|agent| agent.name.eq_ignore_ascii_case(&run.role))
        };
        if run.definition == DefinitionSource::Custom && !is_defined() {
            return Some(SubagentContinueRefusal::DefinitionGone);
        }
        let path = run.worktree.as_ref()?;
        if self.has_worktree(subagent_id) {
            return None;
        }
        let commit = run.base_commit.as_ref();
        let Some(commit) = commit.filter(|_| ended.is_worktree_unchanged) else {
            return Some(SubagentContinueRefusal::WorktreeGone);
        };
        let is_occupied = std::fs::read_dir(path).is_ok_and(|mut files| files.next().is_some());
        let sandbox = self.resolve_parent_workspace_sandbox(parent_session_id);
        (is_occupied && !sandbox.is_some_and(|sandbox| is_worktree_at(&sandbox, path, commit)))
            .then_some(SubagentContinueRefusal::WorktreeOccupied)
    }

    fn has_worktree(&self, subagent_id: &str) -> bool {
        self.preserved_worktree(subagent_id)
            .is_some_and(|worktree| worktree.worktree_path.join(".git").exists())
    }

    /// Of `nodes`, which the conversation of `parent_session_id` shows, by id.
    /// Without a `refusal_of_all` each one that did not finish is asked for its own.
    pub(crate) fn overviews(
        &self,
        parent_session_id: &str,
        nodes: &[SubagentNode],
        refusal_of_all: Option<SubagentContinueRefusal>,
    ) -> BTreeMap<String, SubagentOverview> {
        let owner = self.owner_of(parent_session_id);
        let agents = OnceCell::new();
        let overview = |node: &SubagentNode| {
            let id = node.subagent_id.as_str();
            let working = self.entries.lock().ok().and_then(|entries| {
                let entry = entries.get(id).filter(|entry| entry.is_active())?;
                Some((entry.progress.clone(), entry.owner != owner))
            });
            if let Some((progress, is_of_other)) = working {
                return SubagentOverview {
                    progress,
                    is_of_other,
                    ..SubagentOverview::default()
                };
            }
            let ended = self.ended_run(id);
            let is_unfinished = matches!(
                node.status,
                SubAgentRunStatus::Failed | SubAgentRunStatus::Cancelled
            );
            SubagentOverview {
                has_worktree: self.has_worktree(id),
                is_of_other: ended.run.as_ref().is_some_and(|run| run.owner != owner),
                refusal: is_unfinished
                    .then(|| {
                        refusal_of_all
                            .or_else(|| self.refusal(parent_session_id, id, &ended, &agents))
                    })
                    .flatten(),
                progress: ended.progress,
            }
        };
        let overviews = nodes.iter();
        overviews
            .map(|node| (node.subagent_id.clone(), overview(node)))
            .collect()
    }

    fn ended_run(&self, subagent_id: &str) -> EndedRun {
        let known = self.ended.lock().ok();
        if let Some(known) = known.and_then(|known| known.get(subagent_id).cloned()) {
            return known;
        }
        let request = AgentSessionGetRequest {
            session_id: child_session_id(subagent_id),
        };
        let Ok(session) = self.sessions.get(request) else {
            return EndedRun::default();
        };
        let read = EndedRun::of(&session);
        if let Ok(mut known) = self.ended.lock() {
            known.insert(subagent_id.to_owned(), read.clone());
        }
        read
    }

    pub(crate) fn is_at_work(&self, subagent_id: &str) -> bool {
        let entries = self.entries.lock();
        entries.is_ok_and(|entries| {
            entries
                .get(subagent_id)
                .is_some_and(ActiveSubagentEntry::is_active)
        })
    }

    /// The result of `run` is handed over. A later start of the program does not do it again,
    /// unless this could not be noted, which returns `false`.
    pub(crate) fn note_delivered(&self, run: &SubagentRunOutcome) -> bool {
        run.status != SubAgentRunStatus::Completed
            || self.note_in_own_log(&run.child_session_id, delivered)
    }

    /// Only while the subagent does not work. Returns whether it is noted.
    fn note_in_own_log(
        &self,
        child_session_id: &str,
        event: impl Fn(&AgentSession) -> AgentEvent,
    ) -> bool {
        let Ok(session) = self.sessions.get(AgentSessionGetRequest {
            session_id: child_session_id.to_owned(),
        }) else {
            return false;
        };
        let sequence = session.next_event_sequence + 1;
        let event = AgentEventEnvelope {
            session_id: session.session_id.clone(),
            sequence,
            meta: event_meta(format!("noted-{sequence}"), now_unix_ms()),
            event: event(&session),
        };
        let request = AgentSessionAppendRequest {
            session_id: session.session_id,
            messages: Vec::new(),
            events: vec![event],
            advance_turn: false,
        };
        self.sessions.append(request).is_ok()
    }

    /// Ends the subagents that worked when the program died, by the logs `sessions`, and finds the
    /// results that nobody received. Only the logs of the parents change, and those not again when
    /// the program starts once more.
    ///
    /// `of` is a conversation with its session if only that one is still to be settled. Nothing is
    /// said about those [`Self::waiting_for_logs`]. Fails if an end could not be stored.
    pub(crate) fn settle_after_restart(
        &self,
        scan: &SessionScan,
        of: Option<(&lilia_contracts::ConversationId, &str)>,
    ) -> Result<(), HarnessError> {
        let sessions = &scan.sessions;
        let missed: HashSet<&str> = missed_subagents(scan).collect();
        let by_id = by_id(sessions);
        let log_of = |id: &str| {
            let child = by_id.get(child_session_id(id).as_str())?;
            child.subagents.own.as_ref()
        };
        // A fork heard nothing more of the subagents that worked when it was made.
        let told_to_parent = |id: &str| {
            let parent = log_of(id)?.run.as_ref()?.parent_session.as_str();
            let named = by_id.get(parent)?.subagents.named.get(id)?;
            (!is_open(&named.status)).then_some(named)
        };
        let mut ended: BTreeMap<&str, Vec<PendingParentStatus>> = BTreeMap::new();
        for session in sessions {
            for (id, named) in &session.subagents.named {
                if is_open(&named.status) && !missed.contains(id.as_str()) {
                    let mut status = end_found_in(id, log_of(id), Some(named.turn_id.clone()));
                    if let Some(told) = told_to_parent(id) {
                        status.status = told.status.clone();
                        status.summary = told.summary.clone();
                        status.end_cause = told.end_cause;
                    }
                    ended.entry(&session.session_id).or_default().push(status);
                }
            }
        }
        let worktrees = self.preserved_worktrees.lock();
        let worktrees = worktrees.map(|known| known.clone()).unwrap_or_default();
        let of_worktrees = worktrees
            .iter()
            .map(|(id, worktree)| (id.as_str(), worktree.parent_session_id.as_str()));
        let of_logs = sessions.iter().filter_map(|session| {
            let run = session.subagents.own.as_ref()?.run.as_ref()?;
            let id = session.session_id.strip_prefix(CHILD_SESSION_PREFIX)?;
            Some((id, run.parent_session.as_str()))
        });
        let of_logs: BTreeMap<&str, &str> = of_worktrees.chain(of_logs).collect();
        for (&id, &parent) in &of_logs {
            let is_unnamed = by_id
                .get(parent)
                .is_some_and(|parent| !parent.subagents.named.contains_key(id));
            if is_unnamed && !missed.contains(id) {
                let status = end_found_in(id, log_of(id), None);
                ended.entry(parent).or_default().push(status);
            }
        }
        ended.retain(|parent, _| of.is_none_or(|(_, session)| session == *parent));
        let mut settled = Ok(());
        for (parent, statuses) in ended {
            let appended = self.append_parent_statuses_now(parent, statuses);
            if let Some(error) = appended.err().and_then(storage_error) {
                settled = Err(error);
            }
        }
        let owner = of.map(|(conversation, _)| conversation.as_str());
        self.find_undelivered(scan, &by_id, &worktrees, owner);
        settled
    }

    /// The logs of subagents that the database did not give and whose results the agent may not know
    /// yet, by the session that waits for them.
    pub(crate) fn waiting_for_logs(&self, scan: &SessionScan) -> HashMap<String, Vec<String>> {
        let by_id = by_id(&scan.sessions);
        let mut waiting: HashMap<String, Vec<String>> = HashMap::new();
        for id in missed_subagents(scan) {
            if let Some(hearer) = self.hearer_of(id, &by_id)
                && hearer.end_of(id).is_none_or(may_have_result)
                && !self.is_told(&hearer, id)
            {
                let session = hearer.session().to_owned();
                waiting
                    .entry(session)
                    .or_default()
                    .push(child_session_id(id));
            }
        }
        waiting
    }

    /// Who has the subagent `id`, found without its log. A fork hears nothing of those that it
    /// copied.
    fn hearer_of<'a>(
        &self,
        id: &str,
        by_id: &HashMap<&'a str, &'a ScannedSession>,
    ) -> Option<Hearer<'a>> {
        let store = self.product_store.as_ref()?;
        let worktree = self.preserved_worktree(id);
        let parent = worktree.map(|worktree| worktree.parent_session_id);
        by_id.keys().find_map(|session| {
            let line = line_of(session, by_id);
            let named = line.iter().filter_map(|one| one.subagents.named.get(id));
            let since = named.map(|named| named.since_ms).min();
            let is_parent = line
                .iter()
                .any(|one| parent.as_ref() == Some(&one.session_id));
            if since.is_none() && !is_parent {
                return None;
            }
            let conversation = store.find_conversation_by_session(session).ok()??;
            let bindings = store.list_bindings_for_conversation(&conversation).ok()?;
            let is_bound = bindings.first()?.agent_session.as_str() == *session;
            let conversation = store.get_conversation(&conversation).ok()?;
            let is_copied = conversation.forked_from.is_some()
                && since.is_some_and(|since| (since as i64) < conversation.created_at);
            (is_bound && !is_copied).then(|| Hearer {
                conversation: conversation.id.as_str().to_owned(),
                line,
            })
        })
    }

    fn is_told(&self, hearer: &Hearer<'_>, id: &str) -> bool {
        hearer.line.iter().any(|session| {
            let session_id = session.session_id.clone();
            let log = self.sessions.get(AgentSessionGetRequest { session_id });
            log.is_ok_and(|log| tells_result(&log, id))
        })
    }

    /// Says of the subagents with a damaged log that their results are gone, unless the agent knows
    /// the result or this already.
    fn lost_results(
        &self,
        scan: &SessionScan,
        by_id: &HashMap<&str, &ScannedSession>,
        owner: Option<&str>,
    ) -> Vec<(TurnsOf, SubagentRunOutcome)> {
        let lost = scan.failed.iter().filter(|(_, error)| error.is_log_lost());
        let lost = lost.filter_map(|(session, _)| session.strip_prefix(CHILD_SESSION_PREFIX));
        lost.filter_map(|id| {
            let hearer = self.hearer_of(id, by_id)?;
            let is_open = hearer
                .end_of(id)
                .is_none_or(|end| may_have_result(end) || end.summary == lost_log());
            if owner.is_some_and(|owner| owner != hearer.conversation)
                || !is_open
                || self.is_told(&hearer, id)
            {
                return None;
            }
            let turns = TurnsOf {
                owner: hearer.conversation,
                automation: None,
            };
            let reason = lilia_contracts::harness_subagent_lost_result();
            let budget = DelegationBudget {
                max_context_tokens: None,
                max_total_tokens: None,
                max_cost_microunits: None,
                deadline_unix_ms: None,
                max_child_steps: None,
            };
            let spec = SubagentTaskSpec::default();
            let mut outcome = failed_outcome(id.to_owned(), &spec, &budget, reason);
            outcome.output = reason.to_owned();
            Some((turns, outcome))
        })
        .collect()
    }

    fn find_undelivered(
        &self,
        scan: &SessionScan,
        by_id: &HashMap<&str, &ScannedSession>,
        worktrees: &BTreeMap<String, PreservedSubagentWorktree>,
        owner: Option<&str>,
    ) {
        let mut found = Vec::new();
        for session in &scan.sessions {
            let Some(id) = session.session_id.strip_prefix(CHILD_SESSION_PREFIX) else {
                continue;
            };
            let Some(log) = &session.subagents.own else {
                continue;
            };
            let (Some(run), Some(answer)) = (&log.run, &log.answer) else {
                continue;
            };
            if owner.is_some_and(|owner| owner != run.owner)
                || answer.is_delivered
                || !self.is_result_wanted(id, run, by_id)
            {
                continue;
            }
            let mut output = answer.output.clone();
            let worktree = worktrees.get(id).map(|worktree| &worktree.worktree_path);
            let worktree_path = worktree.map(|path| path.display().to_string());
            if let Some(path) = &worktree_path {
                output.push_str(&format!("\n\nIsolated Git worktree preserved at: {path}"));
            }
            let turns = TurnsOf {
                owner: run.owner.clone(),
                automation: run.automation.clone(),
            };
            let outcome = SubagentRunOutcome {
                subagent_id: id.to_owned(),
                child_session_id: session.session_id.clone(),
                role: run.role.clone(),
                status: SubAgentRunStatus::Completed,
                summary: answer.summary.clone(),
                output,
                effective_budget: DelegationBudget {
                    max_context_tokens: None,
                    max_total_tokens: run.max_total_tokens,
                    max_cost_microunits: None,
                    deadline_unix_ms: None,
                    max_child_steps: Some(run.max_steps),
                },
                effective_scope: DelegationScope {
                    allowed_tools: run.tools.clone(),
                    allowed_permissions: Vec::new(),
                    inherit_conversation: false,
                    inherit_knowledge: true,
                },
                worktree_path,
                worktree_diff_summary: None,
            };
            found.push((log.last_event_ms, turns, outcome));
        }
        found.sort_by_key(|(at, ..)| *at);
        let found = found
            .into_iter()
            .map(|(_, turns, outcome)| (turns, outcome));
        let found: Vec<_> = found.chain(self.lost_results(scan, by_id, owner)).collect();
        if let Ok(mut background) = self.background.lock() {
            // What was found without the log of the conversation.
            background
                .finished
                .retain(|turns, _| owner != Some(turns.owner.as_str()));
            for (turns, outcome) in found {
                background.finished.entry(turns).or_default().push(outcome);
            }
        }
    }

    /// Whether the conversation still goes on from where it started the subagent, and nobody
    /// stopped that.
    fn is_result_wanted(
        &self,
        id: &str,
        run: &SubagentRun,
        by_id: &HashMap<&str, &ScannedSession>,
    ) -> bool {
        let parent = run.parent_session.as_str();
        let told = by_id
            .get(parent)
            .and_then(|parent| parent.subagents.named.get(id));
        if told.is_some_and(|told| {
            matches!(
                told.status,
                SubAgentRunStatus::Failed | SubAgentRunStatus::Cancelled
            )
        }) {
            return false;
        }
        let bound = self.product_store.as_ref().and_then(|store| {
            let conversation = lilia_contracts::ConversationId::new(run.owner.clone()).ok()?;
            let bindings = store.list_bindings_for_conversation(&conversation).ok()?;
            Some(bindings.first()?.agent_session.as_str().to_owned())
        });
        bound.is_some_and(|bound| {
            goes_on_from(&bound, parent, |session_id| {
                let subagents = &by_id.get(session_id)?.subagents;
                let names_it = subagents.named.contains_key(id);
                Some((names_it, subagents.compacted_from.clone()))
            })
        })
    }

    /// Whether the conversation at `session_id` still has the turn that started the subagent. The
    /// user may have rewound it since.
    fn is_started_in(&self, session_id: &str, subagent_id: &str) -> bool {
        let log = |session_id: String| self.sessions.get(AgentSessionGetRequest { session_id });
        let entries = self.entries.lock().ok();
        let parent = entries.and_then(|entries| {
            let entry = entries.get(subagent_id)?;
            Some(entry.record.parent_session_id.clone())
        });
        let parent = parent.or_else(|| {
            let own = log(child_session_id(subagent_id)).ok()?;
            Some(SubagentRun::of(&own)?.parent_session)
        });
        let parent = parent.or_else(|| {
            let worktree = self.preserved_worktree(subagent_id)?;
            Some(worktree.parent_session_id)
        });
        // Without its log, the sessions that name it still tell.
        goes_on_from(session_id, &parent.unwrap_or_default(), |session_id| {
            let session = log(session_id.to_owned()).ok()?;
            let subagents = ScannedSubagents::of(&session);
            let names_it = subagents.named.contains_key(subagent_id);
            Some((names_it, subagents.compacted_from))
        })
    }

    fn forget_turn(&self, subagent_id: &str) {
        if let Ok(mut ended) = self.ended.lock() {
            ended.remove(subagent_id);
        }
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
                end_cause: entry.end_cause,
            })
            .collect()
    }

    pub fn inspect_subagent_worktree_diff(
        &self,
        subagent_id: &str,
    ) -> Result<SubagentWorktreeDiff, HarnessError> {
        let preserved = self.preserved_worktree(subagent_id.trim()).ok_or_else(|| {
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
        let preserved = self.preserved_worktree(target_id).ok_or_else(|| {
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
            let changed_tracked = split_paths(&git_diff_to_apply(
                &preserved.worktree_path,
                &["--name-only", "-z", "--no-renames", base_ref],
            )?);
            let mut applied = BTreeSet::new();

            let diff_bytes = if !changed_tracked.is_empty()
                || !status.staged.is_empty()
                || !status.unstaged.is_empty()
            {
                git_diff_to_apply(&preserved.worktree_path, &["--binary", base_ref])?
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
        let Some(entry) = self.preserved_worktree(target_id) else {
            return Ok(false);
        };
        let parent_sandbox = self
            .resolve_parent_workspace_sandbox(&entry.parent_session_id)
            .ok_or_else(|| {
                HarnessError::Agent(
                    "parent workspace root is unavailable for worktree cleanup".into(),
                )
            })?;
        self.remove_worktree(&parent_sandbox, target_id, &entry)?;
        Ok(true)
    }

    fn remove_worktree(
        &self,
        parent_sandbox: &WorkspaceSandbox,
        subagent_id: &str,
        worktree: &PreservedSubagentWorktree,
    ) -> Result<(), HarnessError> {
        {
            let _lock = self
                .worktree_git_lock
                .lock()
                .map_err(|_| HarnessError::Runtime("worktree git lock poisoned".into()))?;
            git_worktree_remove(parent_sandbox, &worktree.worktree_path, true)
                .map_err(|err| HarnessError::Agent(err.to_string()))?;
        }
        self.change_worktrees(|worktrees| {
            worktrees.remove(subagent_id);
        })
    }

    /// Merges durable `SubagentNode`s projected from `SessionStore` events with live in-flight
    /// subagents tracked by this manager (so UI sees live running/queued/cancelled children even
    /// while the parent turn is still in flight).
    /// The conversation may show subagents of the one it was forked from as well. While its own log
    /// has no end for them, they are as they are there.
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
            let known = index_by_id.get(&entry.record.subagent_id);
            let is_followed = known.is_some_and(|&idx| is_open(&persisted[idx].status));
            if entry.owner != owner && !is_followed {
                continue;
            }
            if let Some(&idx) = index_by_id.get(&entry.record.subagent_id) {
                let node = &mut persisted[idx];
                if node.child_session_id.is_none() {
                    node.child_session_id = Some(entry.record.child_session_id.clone());
                }
                node.status = entry.record.status.clone();
                node.end_cause = entry.end_cause;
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
                    end_cause: entry.end_cause,
                });
            }
        }
        persisted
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
            let _ = self.append_parent_statuses_now(parent_session_id, pending);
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
                entry.end_cause = Some(SubagentEndCause::Stopped);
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
                Some(SubagentEndCause::Stopped),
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
                            &Earlier::default(),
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
            for run in &runs {
                self.note_delivered(run);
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
                    &Earlier::default(),
                    is_parallel,
                    spec,
                )?);
            }
            for run in &runs {
                self.note_delivered(run);
            }
            Ok(SubagentExecutionResult {
                mode: effective_mode,
                runs,
            })
        }
    }

    fn first_prompt(
        &self,
        parent_session_id: &str,
        plan: &SpawnPlan,
        spec: &SubagentTaskSpec,
        role: &str,
        custom_agent: Option<&CustomAgentDefinition>,
    ) -> String {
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
            .map(|def| def.system_prompt.trim())
            .filter(|s| !s.is_empty())
        {
            role_instructions.push(format!("Custom role (`{role}`):\n{custom_prompt}"));
        } else if let Some(builtin_role) = lilia_contracts::harness_subagent_role_prompt(role) {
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
            && let Some(summary) = plan.inherited_summary.as_deref()
            && !summary.is_empty()
        {
            prompt_sections.push(format!("Parent context summary:\n{summary}"));
        }
        format!(
            "{}\n\nAssigned subtask:\n{}",
            prompt_sections.join("\n\n"),
            spec.prompt
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_single_child(
        &self,
        subagent_id: &str,
        parent_session_id: &str,
        parent_turn_id: Option<&str>,
        parent_call_id: Option<&str>,
        plan: &SpawnPlan,
        earlier: &Earlier,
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
        let child_session_id = child_session_id(&subagent_id);
        let role = role_of(spec).to_owned();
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
        let custom_read_only = custom_agent
            .as_ref()
            .is_some_and(CustomAgentDefinition::is_read_only);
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
        let max_steps = effective_budget
            .max_child_steps
            .unwrap_or(DEFAULT_SUBAGENT_MAX_STEPS)
            .clamp(1, MAX_SUBAGENT_STEPS);
        // A subagent spawns no subagents. The lists and tasks belong to its parent, and so does
        // what the design principles say.
        effective_scope
            .allowed_tools
            .retain(|tool| is_for_subagents(tool));
        if let Some(run) = &earlier.run {
            effective_scope
                .allowed_tools
                .retain(|tool| run.tools.contains(tool));
        }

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

        let background = self.background.lock();
        if !background.is_ok_and(|runs| runs.running.contains_key(&subagent_id)) {
            self.enter(
                &subagent_id,
                (parent_session_id, parent_turn_id, parent_call_id),
                spec,
                self.turns_of_child(parent_session_id, &child_session_id),
            );
        }
        let entered = self.entries.lock().ok().and_then(|mut entries| {
            let entry = entries.get_mut(&subagent_id)?;
            entry.progress.max_steps = Some(max_steps);
            entry.progress.max_total_tokens = effective_budget.max_total_tokens;
            let turns = TurnsOf {
                owner: entry.owner.clone(),
                automation: entry.automation.clone(),
            };
            let cancel_flag = Arc::clone(&entry.cancel_flag);
            Some((turns, cancel_flag, Arc::clone(&entry.cancel_notify)))
        });
        let (turns, cancel_flag, cancel_notify) = entered
            .ok_or_else(|| HarnessError::Runtime("subagent registry mutex poisoned".into()))?;

        let mut child_prompt = if earlier.run.is_some() {
            spec.prompt.clone()
        } else {
            self.first_prompt(parent_session_id, plan, spec, &role, custom_agent.as_ref())
        };

        let write_permitted = !spec.read_only
            && !parent_plan_mode
            && effective_scope
                .allowed_permissions
                .iter()
                .any(|p| p == "write" || p == "*");
        let child_permission_mode = if !write_permitted {
            AgentPermissionMode::ReadOnly
        } else if let Some(run) = &earlier.run {
            let now = LiliaPermissionMode::from_agent_mode(parent_permission_mode);
            now.at_most(run.mode).as_agent_mode()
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
            .and_then(CustomAgentDefinition::own_model);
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
                None,
            );
        }

        let want_worktree =
            (is_parallel && !spec.read_only && !parent_plan_mode && write_permitted)
                || spec.isolate_worktree;
        let mut worktree_guard: Option<WorktreeIsolationGuard> = None;
        if earlier
            .run
            .as_ref()
            .is_some_and(|run| run.worktree.is_some())
        {
            let worktrees = self.preserved_worktrees.lock().ok();
            let worktree = worktrees.and_then(|known| known.get(&subagent_id).cloned());
            worktree_guard =
                worktree
                    .zip(earlier.sandbox.clone())
                    .map(|(worktree, parent_sandbox)| WorktreeIsolationGuard {
                        manager: self,
                        subagent_id: subagent_id.clone(),
                        parent_sandbox,
                        worktree_path: worktree.worktree_path,
                        base_commit: worktree.base_commit,
                        is_kept: true,
                    });
            if worktree_guard.is_none() {
                self.release_worktree(&subagent_id);
                let reason = SubagentContinueRefusal::WorktreeGone.user_message();
                self.fail_subagent_start(
                    &subagent_id,
                    parent_session_id,
                    parent_turn_id,
                    parent_call_id,
                    reason,
                    false,
                );
                return Err(HarnessError::Agent(reason.into()));
            }
        } else if want_worktree
            && let Some(parent_sandbox) = self.resolve_parent_workspace_sandbox(parent_session_id)
            && git_status(&parent_sandbox)
                .map(|st| st.is_git_repo)
                .unwrap_or(false)
        {
            let created = self
                .create_worktree(&subagent_id, &parent_sandbox)
                .inspect_err(|err| {
                    self.fail_subagent_start(
                        &subagent_id,
                        parent_session_id,
                        parent_turn_id,
                        parent_call_id,
                        &err.to_string(),
                        false,
                    );
                })?;
            let base_commit = Some(created.head_commit);
            let _ = self.change_worktrees(|worktrees| {
                worktrees.insert(
                    subagent_id.clone(),
                    PreservedSubagentWorktree {
                        parent_session_id: parent_session_id.to_owned(),
                        worktree_path: created.path.clone(),
                        base_commit: base_commit.clone(),
                        is_in_use: true,
                    },
                );
            });
            worktree_guard = Some(WorktreeIsolationGuard {
                manager: self,
                subagent_id: subagent_id.clone(),
                parent_sandbox,
                worktree_path: created.path,
                base_commit,
                is_kept: false,
            });
        }
        if let Some(guard) = &worktree_guard {
            self.session_workspace_overrides
                .register(child_session_id.clone(), guard.worktree_path.clone());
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
                        drop(worktree_guard);
                        let reason = format!("failed loading hooks for SubagentStart: {err}");
                        self.fail_subagent_start(
                            &subagent_id,
                            parent_session_id,
                            parent_turn_id,
                            parent_call_id,
                            &reason,
                            false,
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
                    drop(worktree_guard);
                    let reason = format!("SubagentStart hook failed: {err}");
                    self.fail_subagent_start(
                        &subagent_id,
                        parent_session_id,
                        parent_turn_id,
                        parent_call_id,
                        &reason,
                        false,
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
                    drop(worktree_guard);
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
                        false,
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

        let run = SubagentRun {
            parent_session: parent_session_id.to_owned(),
            parent_call: parent_call_id.map(str::to_owned),
            owner: turns.owner,
            automation: turns.automation,
            role: role.clone(),
            title: spec.title.clone(),
            definition: if custom_agent.is_some() {
                DefinitionSource::Custom
            } else if lilia_contracts::harness_subagent_role_prompt(&role).is_some() {
                DefinitionSource::Builtin
            } else {
                DefinitionSource::Unnamed
            },
            tools: effective_scope.allowed_tools.clone(),
            mode: if write_permitted {
                self.child_mode(parent_session_id, &child_session_id)
                    .unwrap_or_else(|| LiliaPermissionMode::from_agent_mode(child_permission_mode))
            } else {
                LiliaPermissionMode::ReadOnly
            },
            max_steps,
            max_total_tokens: effective_budget.max_total_tokens,
            worktree: worktree_guard
                .as_ref()
                .map(|guard| guard.worktree_path.clone()),
            base_commit: worktree_guard
                .as_ref()
                .and_then(|guard| guard.base_commit.clone()),
        };
        let ChildEnd {
            status,
            cause,
            summary,
            mut output,
        } = self.execute_child_loop(ChildLoopParams {
            subagent_id: &subagent_id,
            child_session_id: &child_session_id,
            parent_session_id,
            parent_turn_id,
            parent_call_id,
            role: &role,
            child_profile: &child_profile,
            child_system_instructions: &child_system_instructions,
            child_prompt: &child_prompt,
            run: &run,
            earlier,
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
        let mut is_worktree_unchanged = false;
        if let Some(mut guard) = worktree_guard {
            let changes =
                inspect_worktree_changes(&guard.worktree_path, guard.base_commit.as_deref());
            is_worktree_unchanged = changes.is_none() && guard.worktree_path.exists();
            guard.is_kept = !is_worktree_unchanged;
            if let Some(diff_summary) = changes {
                worktree_path = Some(guard.worktree_path.display().to_string());
                if !output.is_empty() {
                    output.push_str("\n\n");
                }
                output.push_str(&diff_summary);
                worktree_diff_summary = Some(diff_summary);
            }
        }
        if final_status != SubAgentRunStatus::Completed {
            let end = RunEnd {
                cause: match already_cancelled {
                    true => SubagentEndCause::Stopped,
                    false => cause.unwrap_or(SubagentEndCause::Other),
                },
                summary: summary.clone(),
                is_worktree_unchanged,
            };
            self.note_in_own_log(&child_session_id, |log| end.event(log));
        }

        if let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(&subagent_id)
        {
            // It may have been stopped since.
            if already_cancelled || entry.record.status != SubAgentRunStatus::Cancelled {
                entry.record.status = final_status.clone();
                entry.record.summary = summary.clone();
                entry.end_cause = cause;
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
                cause,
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
                        is_worktree_unchanged,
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
                    is_worktree_unchanged,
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
        is_worktree_unchanged: bool,
    ) {
        let end = RunEnd {
            cause: SubagentEndCause::Other,
            summary: reason.to_owned(),
            is_worktree_unchanged,
        };
        self.note_in_own_log(&child_session_id(subagent_id), |log| end.event(log));
        if let Ok(mut guard) = self.entries.lock()
            && let Some(entry) = guard.get_mut(subagent_id)
            && entry.record.status != SubAgentRunStatus::Cancelled
        {
            entry.record.status = SubAgentRunStatus::Failed;
            entry.record.summary = reason.to_owned();
            entry.end_cause = Some(SubagentEndCause::Other);
        }
        self.record_parent_status(
            parent_session_id,
            parent_turn_id,
            parent_call_id,
            subagent_id,
            SubAgentRunStatus::Failed,
            reason,
            Some(SubagentEndCause::Other),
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

    fn execute_child_loop(&self, params: ChildLoopParams<'_>) -> ChildEnd {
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
            run,
            earlier,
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
        let earlier_messages = with_open_calls_answered(&earlier.messages);
        let mut messages: Vec<AgentMessage> = child_system_instructions
            .iter()
            .map(|inst| AgentMessage::system(inst.clone()))
            .collect();
        messages.extend(
            earlier_messages
                .iter()
                .filter(|message| message.role != AgentRole::System)
                .cloned(),
        );
        let user_msg = AgentMessage::user(child_prompt.to_owned());
        messages.push(user_msg.clone());

        let child_log = self.sessions.get(AgentSessionGetRequest {
            session_id: child_session_id.to_owned(),
        });
        let mut child_seq = match child_log {
            Ok(session) => session.next_event_sequence + 1,
            Err(err) => return ChildEnd::failed(SubagentEndCause::Other, err.to_string()),
        };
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
                    SUBAGENT_RUN_META: run,
                })),
            },
        }];
        let mut persisted_messages = match earlier.run {
            Some(_) => Vec::new(),
            None => earlier_messages,
        };
        persisted_messages.push(user_msg);
        self.flush_child_step(
            subagent_id,
            child_session_id,
            None,
            &mut persisted_messages,
            &mut persisted_events,
            false,
        );

        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return ChildEnd::failed(
                SubagentEndCause::Other,
                "failed to create async runtime for subagent",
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
                return ChildEnd::cancelled();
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
                    None,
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
                if let Ok(mut guard) = self.entries.lock()
                    && let Some(entry) = guard.get_mut(subagent_id)
                {
                    entry.progress.note_answer(&generated.usage);
                }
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
                return ChildEnd::cancelled();
            }

            let mut generated = match gen_outcome {
                Ok(res) => res,
                Err(err) => {
                    self.persist_child_transcript(
                        child_session_id,
                        persisted_messages,
                        persisted_events,
                    );
                    return ChildEnd::failed(
                        SubagentEndCause::ModelError,
                        format!(
                            "{role} subagent model error ({}): {}",
                            err.code, err.message
                        ),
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

            note_calls_and_reasoning(&mut generated);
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
                let summary = format!("{role} subagent exceeded delegation token/cost budget");
                return ChildEnd {
                    output: generated.message.content,
                    ..ChildEnd::failed(SubagentEndCause::TokenLimit, summary)
                };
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
                return ChildEnd {
                    status: SubAgentRunStatus::Completed,
                    cause: None,
                    summary,
                    output,
                };
            }

            // Execute child tool calls directly against their target protocol runner so the
            // parent's occupied ToolRouter slot never blocks child tool calls.
            let mut executed_tools: Vec<String> = Vec::new();
            let step_label = format!(
                "{role} subagent running {} ({})",
                generated.tool_calls[0].name,
                generated.tool_calls.len()
            );
            for tool_call in generated.tool_calls {
                executed_tools.push(tool_call.name.clone());
                if cancel_flag.load(Ordering::SeqCst) {
                    self.persist_child_transcript(
                        child_session_id,
                        persisted_messages,
                        persisted_events,
                    );
                    return ChildEnd::cancelled();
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
                // Whatever happens from here on, the log says that the call may have run.
                self.flush_child_step(
                    subagent_id,
                    child_session_id,
                    Some(&step_label),
                    &mut persisted_messages,
                    &mut persisted_events,
                    false,
                );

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
                None,
            );
        }

        self.persist_child_transcript(child_session_id, persisted_messages, persisted_events);
        ChildEnd::failed(
            SubagentEndCause::StepLimit,
            format!("{role} subagent exceeded max_steps ({max_steps})"),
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
        end_cause: Option<SubagentEndCause>,
    ) {
        self.emit_live_update(parent_session_id, child_run_id);
        let pending = PendingParentStatus {
            parent_turn_id: parent_turn_id.map(str::to_owned),
            parent_event_id: parent_event_id.map(str::to_owned),
            child_run_id: child_run_id.to_owned(),
            status,
            summary: summary.to_owned(),
            end_cause,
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
    ) -> AgentResult<()> {
        if statuses.is_empty() {
            return Ok(());
        }
        let session = self.sessions.get(AgentSessionGetRequest {
            session_id: parent_session_id.to_owned(),
        })?;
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
                        details: item.end_cause.map(details_of),
                    },
                },
            });
        }
        let request = AgentSessionAppendRequest {
            session_id: parent_session_id.to_owned(),
            messages: Vec::new(),
            events: envelopes,
            advance_turn: false,
        };
        self.sessions.append(request).map(drop)
    }
}

/// A conversation that may still be told about a subagent.
struct Hearer<'a> {
    conversation: String,
    /// Its session, and before it those that it was compacted from.
    line: Vec<&'a ScannedSession>,
}

impl<'a> Hearer<'a> {
    fn session(&self) -> &'a str {
        &self.line[0].session_id
    }

    /// What was last said about the subagent `id`.
    fn end_of(&self, id: &str) -> Option<&'a NamedSubagent> {
        let mut line = self.line.iter();
        line.find_map(|session| session.subagents.named.get(id))
    }
}

fn line_of<'a>(
    session_id: &str,
    by_id: &HashMap<&'a str, &'a ScannedSession>,
) -> Vec<&'a ScannedSession> {
    let mut line: Vec<&ScannedSession> = by_id.get(session_id).copied().into_iter().collect();
    let mut at = 0;
    while let Some(session) = line.get(at).copied() {
        for before in &session.subagents.compacted_from {
            let is_known = line.iter().any(|one| one.session_id == *before);
            line.extend(by_id.get(before.as_str()).filter(|_| !is_known));
        }
        at += 1;
    }
    line
}

fn by_id(sessions: &[ScannedSession]) -> HashMap<&str, &ScannedSession> {
    let sessions = sessions.iter();
    sessions
        .map(|session| (session.session_id.as_str(), session))
        .collect()
}

fn may_have_result(named: &NamedSubagent) -> bool {
    is_open(&named.status) || named.status == SubAgentRunStatus::Completed
}

/// How a subagent ended whose log cannot be read.
fn lost_log() -> String {
    let interrupted = SubagentEndCause::Interrupted;
    format!("{}，过程无法读取", interrupted.user_message())
}

/// The subagents whose log the database did not give, although it may do so later.
fn missed_subagents(scan: &SessionScan) -> impl Iterator<Item = &str> {
    let failed = scan.failed.iter().filter(|(_, error)| !error.is_log_lost());
    failed.filter_map(|(session, _)| session.strip_prefix(CHILD_SESSION_PREFIX))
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
                let turns = self.manager.turns_of(parent_session_id);
                let (finished, running) = self.manager.wait_background(
                    parent_session_id,
                    &input.subagent_ids,
                    Some(Duration::from_secs(timeout)),
                    &|| false,
                );
                let (finished, not_noted) = finished
                    .into_iter()
                    .partition(|run| self.manager.note_delivered(run));
                self.manager.put_back(turns, not_noted);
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
            task.title = task.title.as_deref().and_then(shortened_display_name);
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
        title: request.title.as_deref().and_then(shortened_display_name),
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

/// A subagent works in its worktree until this drops, which removes the worktree again.
struct WorktreeIsolationGuard<'a> {
    manager: &'a SubagentManager,
    subagent_id: String,
    parent_sandbox: WorkspaceSandbox,
    worktree_path: PathBuf,
    base_commit: Option<String>,
    /// It holds something that only the user may throw away.
    is_kept: bool,
}

impl Drop for WorktreeIsolationGuard<'_> {
    fn drop(&mut self) {
        let manager = self.manager;
        manager
            .session_workspace_overrides
            .unregister(&child_session_id(&self.subagent_id));
        if !self.is_kept {
            let _guard = manager.worktree_git_lock.lock().ok();
            let _ = git_worktree_remove(&self.parent_sandbox, &self.worktree_path, true);
        }
        if self.worktree_path.exists() {
            manager.release_worktree(&self.subagent_id);
        } else {
            let _ = manager.change_worktrees(|worktrees| {
                worktrees.remove(&self.subagent_id);
            });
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
    let parent_head_out = read_only_git(parent_root, ["rev-parse", "HEAD"])
        .and_then(|mut git| git.output())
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
    let mb_out = read_only_git(worktree_path, ["merge-base", "HEAD", &parent_head])
        .and_then(|mut git| git.output())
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
    let args = ["diff", "--name-only", "-z", "--no-renames", revspec];
    let Ok(out) = read_only_git(worktree_path, args).and_then(|mut git| git.output()) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    split_paths(&out.stdout)
}

/// Compares a worktree for changes that go into the parent with `git apply`, which passes them
/// through the filters of the repository. So does this.
fn git_diff_to_apply(worktree_path: &Path, args: &[&str]) -> Result<Vec<u8>, HarnessError> {
    let diff_out = std::process::Command::new("git")
        .args(READABLE_OUTPUT)
        .args(["-c", "core.fsmonitor=", "diff"])
        .args(PLAIN_PATCH)
        .args(args)
        .current_dir(worktree_path)
        .output()
        .map_err(HarnessError::Io)?;
    if !diff_out.status.success() {
        return Err(HarnessError::Agent(format!(
            "git diff in worktree failed: {}",
            String::from_utf8_lossy(&diff_out.stderr).trim()
        )));
    }
    Ok(diff_out.stdout)
}

fn split_paths(listed: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(listed)
        .split_terminator('\0')
        .map(ToOwned::to_owned)
        .collect()
}

fn git_diff_against_bounded(
    worktree_path: &Path,
    base_ref: &str,
    max_bytes: usize,
) -> (String, bool) {
    let Ok(out) = read_only_git(worktree_path, ["diff", base_ref]).and_then(|mut git| git.output())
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

/// Whether an unchanged worktree of the repository stands at `path`, as it was made from `commit`.
fn is_worktree_at(sandbox: &WorkspaceSandbox, path: &Path, commit: &str) -> bool {
    let Ok(place) = path.canonicalize() else {
        return false;
    };
    let is_known = git_worktree_list(sandbox).is_ok_and(|worktrees| {
        worktrees.iter().any(|worktree| {
            worktree.head.as_deref() == Some(commit)
                && Path::new(&worktree.path)
                    .canonicalize()
                    .is_ok_and(|at| at == place)
        })
    });
    is_known && inspect_worktree_changes(path, Some(commit)).is_none()
}

fn inspect_worktree_changes(
    worktree_path: &std::path::Path,
    base_commit: Option<&str>,
) -> Option<String> {
    let sandbox = WorkspaceSandbox::new(worktree_path).ok()?;
    let mut lines = vec![format!(
        "Isolated Git worktree preserved at: {}",
        worktree_path.display()
    )];
    let Ok(status) = git_status(&sandbox) else {
        return Some(lines.remove(0));
    };
    let committed_files = base_commit
        .map(|base| git_changed_files_against(worktree_path, &format!("{base}..HEAD")))
        .unwrap_or_default();
    let Ok(submodules) = git_checked_out_submodules(&sandbox) else {
        return Some(lines.remove(0));
    };
    let has_changes = !committed_files.is_empty()
        || !submodules.is_empty()
        || !status.staged.is_empty()
        || !status.unstaged.is_empty()
        || !status.untracked.is_empty();
    if !has_changes {
        return None;
    }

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
    if !submodules.is_empty() {
        lines.push(format!(
            "Checked out submodules, whose uncommitted files are not listed: {}",
            submodules.join(", ")
        ));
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
    fn comparing_a_worktree_runs_no_diff_program_of_the_repository() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).expect("create repo");
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgSign=false", "-c", "core.autocrlf=false"])
                .args(args)
                .current_dir(&repo)
                .output()
                .expect("run git");
            assert!(done.status.success(), "git {args:?}: {done:?}");
            done.stdout
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("notes.txt"), "plain\n").expect("write base");
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let mark = temp.path().join("ran").display().to_string();
        let mark = mark.replace('\\', "/");
        let command = |rest: &str| format!("echo ran >>'{mark}'; {rest}");
        git(&["config", "diff.external", &command("true")]);
        git(&["config", "diff.d.textconv", &command("cat")]);
        git(&["config", "filter.f.clean", &command("tr a-z A-Z")]);
        std::fs::write(
            repo.join(".git/info/attributes"),
            "notes.txt diff=d filter=f\n",
        )
        .expect("write attributes");
        std::fs::write(repo.join("notes.txt"), "changed\n").expect("change file");

        assert_eq!(git_changed_files_against(&repo, "HEAD"), ["notes.txt"]);
        let (shown, _) = git_diff_against_bounded(&repo, "HEAD", 4096);
        assert!(shown.contains("\n-plain\n+changed\n"), "{shown}");
        assert!(!temp.path().join("ran").exists());

        // What goes into the parent holds what the filter makes of the file, as a commit would.
        let applied = git_diff_to_apply(&repo, &["--binary", "HEAD"]).expect("diff to apply");
        let applied = String::from_utf8_lossy(&applied).into_owned();
        assert!(applied.contains("\n-plain\n+CHANGED\n"), "{applied}");
    }

    #[test]
    fn a_worktree_with_edits_in_a_submodule_counts_as_changed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let git = |root: &Path, args: &[&str]| {
            let done = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args([
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "protocol.file.allow=always",
                ])
                .args(args)
                .current_dir(root)
                .output()
                .expect("run git");
            assert!(done.status.success(), "git {args:?}: {done:?}");
        };
        let [inner, repo] = ["inner", "repo"].map(|name| temp.path().join(name));
        for root in [&inner, &repo] {
            std::fs::create_dir(root).expect("create repo");
            git(root, &["init", "-q"]);
            std::fs::write(root.join("notes.txt"), "plain\n").expect("write base");
            git(root, &["add", "."]);
            git(root, &["commit", "-qm", "base"]);
        }
        let source = inner.display().to_string();
        git(&repo, &["submodule", "--quiet", "add", &source, "module"]);
        git(&repo, &["commit", "-qm", "module"]);
        let worktree = temp.path().join("worktree");
        let place = worktree.display().to_string();
        git(&repo, &["worktree", "add", "-q", &place]);
        assert_eq!(inspect_worktree_changes(&worktree, Some("HEAD")), None);

        git(&worktree, &["submodule", "--quiet", "update", "--init"]);
        std::fs::write(worktree.join("module/notes.txt"), "changed\n").expect("change file");
        assert!(inspect_worktree_changes(&worktree, Some("HEAD")).is_some());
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
