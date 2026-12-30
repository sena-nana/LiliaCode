use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, mpsc};
use std::time::{Duration, Instant};

use lilia_plugin_browser::{
    BrowserBackend, BrowserSessionManager, BrowserToolRunner,
    CONTEXT_PROVIDER_ID as BROWSER_CONTEXT_PROVIDER_ID,
};
use lilia_plugin_coding::{
    CONTEXT_PROVIDER_ID as CODING_CONTEXT_PROVIDER_ID, CodingContextRunner, CodingPluginConfig,
    CodingToolRunner, LspManager, git_head_commit,
};
use lilia_plugin_creator::{
    CONTEXT_PROVIDER_ID as CREATOR_CONTEXT_PROVIDER_ID, CreatorPluginConfig, CreatorPluginRunner,
    CreatorPluginRuntime, USER_PLUGIN_TOOL_PROTOCOL,
};
use lilia_plugin_extensions::{
    HookDecisionKind, HookEngine, HookPromptEvaluator, SKILLS_ACTIVE_CONTEXT_PROVIDER_ID,
    SKILLS_CONTEXT_PROVIDER_ID, ScopedHookMessageBuffer, SkillDirectoryWatcher,
    SkillDiscoveryReport, SkillsContextConfig,
};
use lilia_plugin_mcp::{MCP_TOOL_PROTOCOL, McpError, McpManagerLookup, McpToolRunner};
use lilia_plugin_project::{
    CONTEXT_PROVIDER_ID as TASK_CONTEXT_PROVIDER_ID, OTHER_PRINCIPLES, PRINCIPLE_GET,
    PRINCIPLE_SOURCE, TaskScope, TaskTools, WRITE_TOOLS, principles_context,
};
use lilia_plugin_ptc::{PtcError, PtcHookDecision, PtcPluginConfig, PtcToolHook};
use lilia_plugin_terminal::{
    AgentProcessManager, PtySessionManager, TerminalExecutionTracker, TerminalPluginConfig,
    TerminalStreamKind, TerminalStreamListener, TerminalToolRunner,
};
use lilia_plugin_web::{WebPluginConfig, WebSearchConfig, WebToolRunner, load_web_search_config};
use lilia_plugin_workspace::{
    CONTEXT_PROVIDER_ID, TREE_CONTEXT_PROVIDER_ID, WorkspaceError, WorkspacePluginConfig,
    WorkspaceResolver, WorkspaceSandbox, WorkspaceToolRunner, collect_static_rules_context_items,
};
use lilia_product::ProductService;
use lilia_storage::{HomeWriter, LiliaDataPaths, PluginRecord, ProjectConsent, SqliteProductStore};
use mutsuki_agent_adapter_anthropic::AnthropicMessagesAdapter;
use mutsuki_agent_adapter_api::{CredentialBroker, ModelProtocolAdapter};
use mutsuki_agent_adapter_openai::{OpenAiCompatibleAdapter, OpenAiResponsesAdapter};
use mutsuki_agent_bundle::{
    AdapterBackedModelProvider, AgentLoop, AgentPluginBundle, AgentRuntimeRunner,
    LiveModelStreamEvent, ModelGateway, ModelStreamSubscription, SessionEventSubscription,
    SessionStore, ToolRegistry,
};
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AGENT_MESSAGE_CONTEXT_INJECTIONS_META,
    AGENT_RUN_PROTOCOL, AGENT_SESSION_APPEND_PROTOCOL, AGENT_TOOL_EXECUTE_PROTOCOL,
    AgentContentPart, AgentError, AgentEvent, AgentEventEnvelope, AgentEventMeta, AgentMessage,
    AgentMessageContextInjection, AgentModelGenerateRequest, AgentPermissionMode, AgentResult,
    AgentRole, AgentRunRequest, AgentRunResult, AgentRunStatus, AgentRuntimeProfile, AgentSession,
    AgentSessionAppendRequest, AgentSessionCreateRequest, AgentSessionForkRequest,
    AgentSessionGetRequest, AgentToolDescriptor, AgentToolExecuteRequest, AgentToolExecuteResult,
    AgentToolListRequest, AgentToolResultMetadata, AgentWireError, ApprovalDenialPolicy,
    ContextInjectionPlacement, CredentialRef, InteractionRequest, InteractionResolution,
    ModelCapability, ModelStreamEvent, PermissionDecision, PermissionDecisionKind,
    PermissionRequest, ProviderInstanceDescriptor, ToolSideEffect,
};
use mutsuki_agent_ext_api::UNINJECTED_CONTEXT_COLLECT_PLUGIN_ID;
use mutsuki_agent_sdk::result_event;
use mutsuki_runtime_contracts::{
    BatchEntry, BatchPayload, CompletionBatch, EntryCompletion, PluginDeploymentKind,
    RunnerContext, RunnerDescriptor, RunnerStatus, RuntimeError, RuntimeProfile,
    RuntimeProfileMode, ScalarValue, Task, TaskHandle, TaskId as RuntimeTaskId, TaskOutcome,
    WorkBatch,
};
use mutsuki_runtime_core::{RunnerIsolation, RunnerManagementHandle, TaskHistoryRetention};
use mutsuki_runtime_host::{
    DeferredHostClient, HostRuntime, HostRuntimeConfig, PluginLifetime, PluginScopeManager,
    RuntimeBootstrapper, ScopeId, TokioAsyncExecutor,
};
use mutsuki_runtime_sdk::{HostControl as _, Runner, RuntimeClientRef, RuntimeResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::HarnessError;
use crate::answered_by::{
    AnsweredBy, AnsweringModels, PricedModel, UnreportedAnswers, by_answering_model,
};
use crate::ask_user::{ask_user_tool_descriptor, pending_interactions_from_events};
use crate::change_recorder::ChangeRecorder;
use crate::checkpoint::{
    CheckpointRestorePreview, CheckpointRestoreResult, RestoreAnyway, STALE_TMP_AGE,
    WorkspaceCheckpointStore, WorkspaceCheckpointSummary, tool_targets,
};
use crate::command_isolation::{CommandIsolationPrefs, CommandIsolationStore};
use crate::compact::{ContextBudgetPlan, estimate_messages_tokens};
use crate::context_cache::LiliaContextPrefixOrder;
use crate::conversation_stops::ConversationStops;
use crate::conversation_tools::{ConversationTools, is_task_over, lock, replace_descriptor};
use crate::conversation_turns::ConversationTurns;
use crate::extension_sources::{ExtensionSources, HookEffects, model_prompt_evaluator};
use crate::gemini::{GEMINI_PROTOCOL, GeminiAdapter};
use crate::mcp_directories::{McpDirectories, McpPlace, McpSources, McpUser, WindowWorkspace};
use crate::memory_service::{
    MEMORY_CONTEXT_PROVIDER_ID, MemoryService, memory_tool_descriptors, memory_tools_plugin,
    scope_of_session,
};
use crate::mode::{LiliaMode, LiliaProfileSpec};
use crate::model_middleware::{
    AdapterMiddlewareContext, PendingDenials, ToolMediaSources, apply_denials,
};
use crate::permission_mode::{
    AutomaticDecision, LiliaPermissionMode, PermissionModeRegistry, PermissionRuleAction,
    extract_command_and_paths_from_args, is_safe_bypass_command, runs_shell_command,
};
use crate::plan_mode::{
    PLAN_PROFILE_SUFFIX, PlanModeRegistry, is_mutating_tool_blocked_in_plan_mode,
    submit_plan_tool_descriptor,
};
use crate::pricing::{ResolvedModelLimits, resolve_model_limits};
use crate::project_commands::SessionProjects;
use crate::prompt_engine::{
    PromptAssemblyInspection, PromptAssemblyInspectionInput, ResolvedPromptTarget,
    assemble_static_system_segments, build_prompt_assembly_inspection,
    filter_user_custom_instructions,
};
use crate::provided_memories::{
    MemoryQuestion, ProfilesWithMemories, ProvidedMemories, UncountedMemories, WithheldMemories,
    drop_inactive, inactive_of_last_turn, is_memory_source, memories_of_last_turn,
    memory_injections,
};
use crate::provider_config::LiliaModelLimits;
use crate::proxy_bridge::{LocalProxyBridge, is_non_loopback_http_endpoint};
use crate::sent_message::SentMessage;
use crate::session_digest::UsageIncreases;
use crate::session_store::{SqliteSessionPersistence, StoredDigest};
use crate::subagent::{
    SessionWorkspaceOverrides, StartedBy, SubagentExecutionResult, SubagentHookDecision,
    SubagentManager, SubagentModel, SubagentNode, SubagentSpawnRequest, SubagentToolHook,
    SubagentToolRunner, SubagentWorktreeDiff, SubagentWorktreeMergeResult, child_session_id,
    project_subagent_tree, tool_descriptors as subagent_tool_descriptors,
    tools_plugin as subagent_tools_plugin,
};
use crate::subagent_run::{SubagentTranscriptEntry, transcript};
use crate::taken_answers::TakenAnswers;
use crate::terminal::LiliaPtyTerminalService;
use crate::todo::{TodoStore, todo_plugin, todo_tool_descriptor};
use crate::trajectory::{LiliaTrajectoryView, pending_approvals_from_events};
use crate::unsaved_files::UnsavedFiles;
use crate::usage_stats::{add_usage, usage_cost_usd};
use crate::waiting_approval::{Denial, JudgedCalls};

pub const DEFAULT_MAX_WORKSPACE_READ_BYTES: usize = 512 * 1024;
pub const DEFAULT_TURN_TIMEOUT_SECS: u64 = 900;
const DEFAULT_IDLE_TURN_TIMEOUT_SECS: u64 = 300;
const TURN_WAIT_SLICE: Duration = Duration::from_secs(2);
const PROVIDER_TIMEOUT_MS: u64 = 180_000;
/// Responses are delivered in one piece, so the wait covers the whole generation.
const RESPONSES_TIMEOUT_MS: u64 = 280_000;
const INTERNAL_ROUTE_ANCHOR_PREFIX: &str = "__lilia.route.";
const PTC_HOOK_SCOPE: &str = "ptc";
const SUBAGENT_HOOK_SCOPE: &str = "subagent";

/// Explicit model provider registration for [`LiliaAgentEngine`].
///
/// Production callers must register real HTTP adapters or leave providers empty
/// (fail-loud `agent.provider_unavailable`). Never register fake/mock providers
/// in production code paths.
#[derive(Clone)]
pub enum LiliaProviderConfig {
    OpenAi {
        provider_id: String,
        endpoint: String,
        model: String,
        credential: CredentialRef,
        credentials: Arc<dyn CredentialBroker>,
        set_as_default: bool,
    },
    OpenAiResponses {
        provider_id: String,
        endpoint: String,
        model: String,
        credential: CredentialRef,
        credentials: Arc<dyn CredentialBroker>,
        set_as_default: bool,
    },
    Anthropic {
        provider_id: String,
        endpoint: String,
        model: String,
        credential: CredentialRef,
        credentials: Arc<dyn CredentialBroker>,
        set_as_default: bool,
    },
    Gemini {
        provider_id: String,
        endpoint: String,
        model: String,
        credential: CredentialRef,
        credentials: Arc<dyn CredentialBroker>,
        set_as_default: bool,
    },
    /// Programmatic [`ModelProtocolAdapter`] backed provider (for explicit adapter injection or tests).
    Adapter {
        descriptor: ProviderInstanceDescriptor,
        adapter: Arc<dyn ModelProtocolAdapter>,
        set_as_default: bool,
    },
    /// Provider configuration augmented with model catalog, optional proxy URL,
    /// custom request headers, and context window override.
    WithOptions {
        base: Box<LiliaProviderConfig>,
        models: Vec<String>,
        proxy_url: Option<String>,
        custom_headers: BTreeMap<String, String>,
        context_window_override: Option<u64>,
        model_limits: BTreeMap<String, LiliaModelLimits>,
    },
}

/// Per-conversation reasoning effort setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    #[default]
    Auto,
    Low,
    Medium,
    High,
}

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn from_str_lossy(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" | "" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    /// Value emitted into Mutsuki `AgentRunRequest.metadata["reasoningEffort"]`.
    /// Returns `None` for `Auto` so adapters with strict effort enums do not reject it.
    pub fn metadata_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConversationModelOverridesState {
    #[serde(default)]
    pub provider_overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub model_overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub reasoning_efforts: BTreeMap<String, ReasoningEffort>,
    #[serde(default)]
    pub temperature_overrides: BTreeMap<String, f32>,
    #[serde(default)]
    pub max_output_tokens_overrides: BTreeMap<String, u32>,
    #[serde(default)]
    pub thinking_budget_overrides: BTreeMap<String, u64>,
    #[serde(default)]
    pub mode_overrides: BTreeMap<String, LiliaMode>,
    /// By the id of the profile.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profile_overrides: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cost_limits_usd: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<ReasoningEffort>,
}

/// Durable registry for per-conversation provider, model, generation parameters, reasoning effort, and mode overrides.
pub struct ConversationModelSettingsRegistry {
    path: PathBuf,
    state: RwLock<ConversationModelOverridesState>,
}

impl ConversationModelSettingsRegistry {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, HarnessError> {
        let path = path.into();
        let state = if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str::<ConversationModelOverridesState>(&raw).unwrap_or_default()
        } else {
            ConversationModelOverridesState::default()
        };
        Ok(Self {
            path,
            state: RwLock::new(state),
        })
    }

    pub fn provider_override(&self, conversation_id: &str) -> Option<String> {
        let key = conversation_id.trim();
        self.state
            .read()
            .ok()
            .and_then(|guard| guard.provider_overrides.get(key).cloned())
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
    }

    pub fn set_provider_override(
        &self,
        conversation_id: &str,
        provider_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.trim().to_owned();
        if key.is_empty() {
            return Err(HarnessError::Runtime("task_id must not be empty".into()));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        match provider_id.map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => {
                guard.provider_overrides.insert(key, p.to_owned());
            }
            None => {
                guard.provider_overrides.remove(&key);
            }
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn model_override(&self, conversation_id: &str) -> Option<String> {
        let key = conversation_id.trim();
        self.state
            .read()
            .ok()
            .and_then(|guard| guard.model_overrides.get(key).cloned())
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
    }

    pub fn set_model_override(
        &self,
        conversation_id: &str,
        model: Option<&str>,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.trim().to_owned();
        if key.is_empty() {
            return Err(HarnessError::Runtime("task_id must not be empty".into()));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        match model.map(str::trim).filter(|m| !m.is_empty()) {
            Some(m) => {
                guard.model_overrides.insert(key, m.to_owned());
            }
            None => {
                guard.model_overrides.remove(&key);
            }
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn default_reasoning_effort(&self) -> ReasoningEffort {
        self.state
            .read()
            .ok()
            .and_then(|guard| guard.default_reasoning_effort)
            .unwrap_or(ReasoningEffort::Auto)
    }

    /// Those of the `conversations` without an effort of their own keep the one they had.
    pub(crate) fn set_default_reasoning_effort(
        &self,
        effort: ReasoningEffort,
        conversations: impl IntoIterator<Item = lilia_contracts::ConversationId>,
    ) -> Result<(), HarnessError> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        let before = guard.default_reasoning_effort.unwrap_or_default();
        if before != effort {
            for conversation in conversations {
                let own = guard
                    .reasoning_efforts
                    .entry(conversation.as_str().to_owned());
                own.or_insert(before);
            }
        }
        guard.default_reasoning_effort = (effort != ReasoningEffort::Auto).then_some(effort);
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn reasoning_effort(&self, conversation_id: &str) -> ReasoningEffort {
        let key = conversation_id.trim();
        self.state
            .read()
            .ok()
            .map(|guard| {
                guard
                    .reasoning_efforts
                    .get(key)
                    .copied()
                    .or(guard.default_reasoning_effort)
                    .unwrap_or(ReasoningEffort::Auto)
            })
            .unwrap_or(ReasoningEffort::Auto)
    }

    pub fn set_reasoning_effort(
        &self,
        conversation_id: &str,
        effort: ReasoningEffort,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.trim().to_owned();
        if key.is_empty() {
            return Err(HarnessError::Runtime("task_id must not be empty".into()));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        let matches_global_default = guard
            .default_reasoning_effort
            .unwrap_or(ReasoningEffort::Auto)
            == effort;
        if matches_global_default {
            guard.reasoning_efforts.remove(&key);
        } else {
            guard.reasoning_efforts.insert(key, effort);
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn temperature_override(&self, conversation_id: &str) -> Option<f32> {
        let key = conversation_id.trim();
        self.state
            .read()
            .ok()
            .and_then(|guard| guard.temperature_overrides.get(key).copied())
            .filter(|v| v.is_finite())
    }

    pub fn set_temperature_override(
        &self,
        conversation_id: &str,
        temperature: Option<f32>,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.trim().to_owned();
        if key.is_empty() {
            return Err(HarnessError::Runtime("task_id must not be empty".into()));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        match temperature.filter(|t| t.is_finite() && (0.0..=2.0).contains(t)) {
            Some(t) => {
                guard.temperature_overrides.insert(key, t);
            }
            None => {
                guard.temperature_overrides.remove(&key);
            }
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn max_output_tokens_override(&self, conversation_id: &str) -> Option<u32> {
        let key = conversation_id.trim();
        self.state
            .read()
            .ok()
            .and_then(|guard| guard.max_output_tokens_overrides.get(key).copied())
            .filter(|&v| v > 0)
    }

    pub fn set_max_output_tokens_override(
        &self,
        conversation_id: &str,
        max_tokens: Option<u32>,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.trim().to_owned();
        if key.is_empty() {
            return Err(HarnessError::Runtime("task_id must not be empty".into()));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        match max_tokens.filter(|&v| v > 0) {
            Some(v) => {
                guard.max_output_tokens_overrides.insert(key, v);
            }
            None => {
                guard.max_output_tokens_overrides.remove(&key);
            }
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn thinking_budget_override(&self, conversation_id: &str) -> Option<u64> {
        let key = conversation_id.trim();
        self.state
            .read()
            .ok()
            .and_then(|guard| guard.thinking_budget_overrides.get(key).copied())
            .filter(|&v| v > 0)
    }

    pub fn set_thinking_budget_override(
        &self,
        conversation_id: &str,
        budget: Option<u64>,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.trim().to_owned();
        if key.is_empty() {
            return Err(HarnessError::Runtime("task_id must not be empty".into()));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        match budget.filter(|&v| v > 0) {
            Some(v) => {
                guard.thinking_budget_overrides.insert(key, v);
            }
            None => {
                guard.thinking_budget_overrides.remove(&key);
            }
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn mode_override(&self, conversation_id: &str) -> Option<LiliaMode> {
        let key = conversation_id.trim();
        self.state
            .read()
            .ok()
            .and_then(|guard| guard.mode_overrides.get(key).copied())
    }

    pub fn set_mode_override(
        &self,
        conversation_id: &str,
        mode: Option<LiliaMode>,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.trim().to_owned();
        if key.is_empty() {
            return Err(HarnessError::Runtime("task_id must not be empty".into()));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        match mode {
            Some(m) => {
                guard.mode_overrides.insert(key, m);
            }
            None => {
                guard.mode_overrides.remove(&key);
            }
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    /// The agent the conversation has instead of the one new conversations get. A mode the user
    /// chose for the conversation comes first.
    pub(crate) fn profile_override(&self, conversation_id: &str) -> Option<String> {
        let state = self.state.read().ok()?;
        state.profile_overrides.get(conversation_id.trim()).cloned()
    }

    pub(crate) fn set_profile_override(
        &self,
        conversation_id: &str,
        profile_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        let key = conversation_id.trim();
        if guard.profile_overrides.get(key).map(String::as_str) == profile_id {
            return Ok(());
        }
        match profile_id {
            Some(profile) => {
                let profile = profile.to_owned();
                guard.profile_overrides.insert(key.to_owned(), profile);
            }
            None => {
                guard.profile_overrides.remove(key);
            }
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn cost_limit_usd(&self, conversation_id: &str) -> Option<f64> {
        self.state
            .read()
            .ok()
            .and_then(|guard| guard.cost_limits_usd.get(conversation_id.trim()).copied())
            .filter(|limit| limit.is_finite() && *limit > 0.0)
    }

    pub fn set_cost_limit_usd(
        &self,
        conversation_id: &str,
        limit: Option<f64>,
    ) -> Result<(), HarnessError> {
        let key = conversation_id.trim().to_owned();
        if key.is_empty() {
            return Err(HarnessError::Runtime("task_id must not be empty".into()));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        match limit.filter(|value| value.is_finite() && *value > 0.0) {
            Some(value) => {
                guard.cost_limits_usd.insert(key, value);
            }
            None => {
                guard.cost_limits_usd.remove(&key);
            }
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    pub fn list_model_overrides(&self) -> BTreeMap<String, String> {
        self.state
            .read()
            .map(|guard| guard.model_overrides.clone())
            .unwrap_or_default()
    }

    pub fn remove_conversation(&self, conversation_id: &str) -> Result<(), HarnessError> {
        let key = conversation_id.trim();
        let mut guard = self
            .state
            .write()
            .map_err(|_| HarnessError::Runtime("task overrides lock poisoned".into()))?;
        let removed_provider = guard.provider_overrides.remove(key).is_some();
        let removed_model = guard.model_overrides.remove(key).is_some();
        let removed_effort = guard.reasoning_efforts.remove(key).is_some();
        let removed_temp = guard.temperature_overrides.remove(key).is_some();
        let removed_max_tok = guard.max_output_tokens_overrides.remove(key).is_some();
        let removed_budget = guard.thinking_budget_overrides.remove(key).is_some();
        let removed_mode = guard.mode_overrides.remove(key).is_some();
        let removed_cost = guard.cost_limits_usd.remove(key).is_some();
        let removed_profile = guard.profile_overrides.remove(key).is_some();
        if !removed_provider
            && !removed_model
            && !removed_effort
            && !removed_temp
            && !removed_max_tok
            && !removed_budget
            && !removed_mode
            && !removed_cost
            && !removed_profile
        {
            return Ok(());
        }
        let cloned = guard.clone();
        drop(guard);
        self.persist(&cloned)
    }

    fn persist(&self, state: &ConversationModelOverridesState) -> Result<(), HarnessError> {
        let body = serde_json::to_string_pretty(state)
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;
        let parent = self.path.parent().map_or(Ok(()), std::fs::create_dir_all);
        parent
            .and_then(|()| std::fs::write(&self.path, body))
            .map_err(|source| HarnessError::NotSaved {
                name: "会话设置",
                source,
            })
    }
}

#[derive(Clone)]
pub struct LiliaAgentEngineConfig {
    writer: HomeWriter,
    pub lilia_home: Option<PathBuf>,
    /// User profile directory whose `.claude` rules, skills and agents are read.
    pub user_home: Option<PathBuf>,
    pub workspace_root: Option<PathBuf>,
    pub workspace_resolver: Option<Arc<dyn WorkspaceResolver>>,
    pub plugins_root: Option<PathBuf>,
    pub ptc_artifacts_dir: Option<PathBuf>,
    pub browser_artifacts_dir: Option<PathBuf>,
    pub browser_user_data_dir: Option<PathBuf>,
    pub browser_backend: Option<Arc<dyn BrowserBackend>>,
    pub web_plugin_config: Option<WebPluginConfig>,
    pub plan_modes: Option<Arc<PlanModeRegistry>>,
    pub permission_modes: Option<Arc<PermissionModeRegistry>>,
    pub product_store: Option<Arc<SqliteProductStore>>,
    pub product_service: Option<Arc<ProductService>>,
    pub memory_service: Option<Arc<MemoryService>>,
    pub enable_llm_memory_extraction: bool,
    pub terminal_stream_listener: Option<TerminalStreamListener>,
    pub subagent_parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
    pub session_workspace_overrides: Option<SessionWorkspaceOverrides>,
    pub active_mode: LiliaMode,
    pub active_mode_resolver: Option<lilia_plugin_creator::ActiveModeResolver>,
    pub scope_manager: Option<PluginScopeManager>,
    pub root_scope: Option<ScopeId>,
    pub max_read_bytes: usize,
    pub profiles: Vec<AgentRuntimeProfile>,
    pub default_model: Option<String>,
    pub providers: Vec<LiliaProviderConfig>,
    pub default_provider_id: Option<String>,
    pub turn_timeout: Duration,
}

impl LiliaAgentEngineConfig {
    pub fn new(writer: &HomeWriter) -> Self {
        Self {
            writer: writer.clone(),
            lilia_home: None,
            user_home: None,
            workspace_root: None,
            workspace_resolver: None,
            plugins_root: None,
            ptc_artifacts_dir: None,
            browser_artifacts_dir: None,
            browser_user_data_dir: None,
            browser_backend: None,
            web_plugin_config: None,
            plan_modes: None,
            permission_modes: None,
            product_store: None,
            product_service: None,
            memory_service: None,
            enable_llm_memory_extraction: true,
            terminal_stream_listener: None,
            subagent_parent_sessions: None,
            session_workspace_overrides: None,
            active_mode: LiliaMode::Standard,
            active_mode_resolver: None,
            scope_manager: None,
            root_scope: None,
            max_read_bytes: DEFAULT_MAX_WORKSPACE_READ_BYTES,
            profiles: Vec::new(),
            default_model: None,
            providers: Vec::new(),
            default_provider_id: None,
            turn_timeout: Duration::from_secs(DEFAULT_TURN_TIMEOUT_SECS),
        }
    }
}

pub struct SessionStreamHandle {
    pub durable: SessionEventSubscription,
    pub live: ModelStreamSubscription,
}

impl std::fmt::Debug for SessionStreamHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStreamHandle")
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct ConversationSessionBindingSnapshot {
    generation: u64,
    session_id: String,
    baseline_after_seq: u64,
}

#[derive(Debug)]
pub struct ConversationSessionTracker {
    state: RwLock<ConversationSessionBindingSnapshot>,
    known_sessions: RwLock<BTreeSet<String>>,
    status_notes: Mutex<VecDeque<String>>,
}

impl ConversationSessionTracker {
    fn new(initial_session_id: &str, baseline_after_seq: u64) -> Self {
        let mut known = BTreeSet::new();
        known.insert(initial_session_id.to_owned());
        Self {
            state: RwLock::new(ConversationSessionBindingSnapshot {
                generation: 1,
                session_id: initial_session_id.to_owned(),
                baseline_after_seq,
            }),
            known_sessions: RwLock::new(known),
            status_notes: Mutex::new(VecDeque::new()),
        }
    }

    pub fn push_status_note(&self, note: impl Into<String>) {
        let text = note.into();
        if text.trim().is_empty() {
            return;
        }
        if let Ok(mut guard) = self.status_notes.lock() {
            if guard.len() >= 32 {
                guard.pop_front();
            }
            guard.push_back(text);
        }
    }

    pub fn drain_status_notes(&self) -> Vec<String> {
        let Ok(mut guard) = self.status_notes.lock() else {
            return Vec::new();
        };
        guard.drain(..).collect()
    }

    fn record_session(&self, session_id: &str, baseline_after_seq: u64) {
        if let Ok(mut known) = self.known_sessions.write() {
            known.insert(session_id.to_owned());
        }
        if let Ok(mut guard) = self.state.write() {
            guard.generation = guard.generation.saturating_add(1);
            guard.session_id = session_id.to_owned();
            guard.baseline_after_seq = baseline_after_seq;
        }
    }

    fn current_snapshot(&self) -> (u64, String, u64) {
        self.state
            .read()
            .map(|guard| {
                (
                    guard.generation,
                    guard.session_id.clone(),
                    guard.baseline_after_seq,
                )
            })
            .unwrap_or((0, String::new(), 0))
    }

    pub fn current_session_id(&self) -> String {
        self.state
            .read()
            .map(|guard| guard.session_id.clone())
            .unwrap_or_default()
    }

    pub fn matches_session(&self, session_id: Option<&str>) -> bool {
        let Some(sid) = session_id else {
            return true;
        };
        self.known_sessions
            .read()
            .map(|known| known.contains(sid))
            .unwrap_or(false)
    }
}

#[derive(Default)]
pub(crate) struct ConversationLiveStreamHub {
    trackers: Mutex<HashMap<String, Arc<ConversationSessionTracker>>>,
    /// Status notes from before the conversation had a tracker.
    waiting_notes: Mutex<HashMap<String, Vec<WaitingNote>>>,
}

struct WaitingNote {
    text: String,
    /// Created when the note is shown, so that the next start does not show it again.
    told: Option<PathBuf>,
}

fn interrupted_undo_note(not_brought_back: &BTreeSet<String>) -> String {
    let mut note = String::from("上次还原没有完成，文件已回到还原之前的样子");
    if !not_brought_back.is_empty() {
        let names: Vec<&str> = not_brought_back.iter().map(String::as_str).collect();
        note.push_str(&format!("，但以下内容没有撤回：{}", names.join("、")));
    }
    note
}

impl ConversationLiveStreamHub {
    fn new() -> Self {
        Self::default()
    }

    fn note_when_opened(&self, conversation_id: String, note: WaitingNote) {
        if let Ok(mut notes) = self.waiting_notes.lock() {
            notes.entry(conversation_id).or_default().push(note);
        }
    }

    fn new_tracker(
        &self,
        conversation_id: &str,
        session_id: &str,
        baseline_after_seq: u64,
    ) -> Arc<ConversationSessionTracker> {
        let tracker = ConversationSessionTracker::new(session_id, baseline_after_seq);
        let notes = self
            .waiting_notes
            .lock()
            .ok()
            .and_then(|mut notes| notes.remove(conversation_id));
        for note in notes.into_iter().flatten() {
            tracker.push_status_note(note.text);
            if let Some(told) = note.told {
                let _ = std::fs::File::create(told);
            }
        }
        Arc::new(tracker)
    }

    fn tracker_for_conversation(
        &self,
        conversation_id: &str,
        initial_session_id: &str,
        baseline_after_seq: u64,
    ) -> Arc<ConversationSessionTracker> {
        let mut guard = self.trackers.lock().unwrap_or_else(|e| e.into_inner());
        let tracker = guard
            .entry(conversation_id.to_owned())
            .or_insert_with(|| {
                self.new_tracker(conversation_id, initial_session_id, baseline_after_seq)
            })
            .clone();
        if let Ok(mut known) = tracker.known_sessions.write() {
            known.insert(initial_session_id.to_owned());
        }
        tracker
    }

    fn record_binding(&self, conversation_id: &str, session_id: &str, baseline_after_seq: u64) {
        let mut guard = self.trackers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tracker) = guard.get(conversation_id) {
            tracker.record_session(session_id, baseline_after_seq);
        } else {
            guard.insert(
                conversation_id.to_owned(),
                self.new_tracker(conversation_id, session_id, baseline_after_seq),
            );
        }
    }

    pub(crate) fn push_status_note(&self, conversation_id: &str, note: impl Into<String>) {
        let tracker = self
            .trackers
            .lock()
            .ok()
            .and_then(|guard| guard.get(conversation_id).cloned());
        if let Some(tracker) = tracker {
            tracker.push_status_note(note);
        }
    }
}

/// Real per-request input token anchor captured from the latest completed model step in a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepContextAnchor {
    pub input_tokens: u64,
    pub model_message_count: usize,
    pub session_message_count: Option<usize>,
}

pub struct ConversationDurableStream {
    bundle: AgentPluginBundle,
    tracker: Arc<ConversationSessionTracker>,
    active_gen: u64,
    active_session_id: String,
    sub: SessionEventSubscription,
}

impl ConversationDurableStream {
    fn maybe_rebind(&mut self) -> Result<Option<Vec<AgentEventEnvelope>>, HarnessError> {
        let (next_gen, next_sid, baseline_after_seq) = self.tracker.current_snapshot();
        if next_gen == self.active_gen && next_sid == self.active_session_id {
            return Ok(None);
        }
        if let Ok(Some(tail)) = self.sub.next_timeout(Duration::ZERO)
            && !tail.is_empty()
        {
            return Ok(Some(tail));
        }
        let next_sub = self
            .bundle
            .sessions
            .subscribe_events(&next_sid, baseline_after_seq)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        self.sub = next_sub;
        self.active_gen = next_gen;
        self.active_session_id = next_sid;
        self.sub
            .next_timeout(Duration::ZERO)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn next_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<Vec<AgentEventEnvelope>>, HarnessError> {
        if let Some(rebound_events) = self.maybe_rebind()? {
            return Ok(Some(rebound_events));
        }
        if timeout.is_zero() {
            return self
                .sub
                .next_timeout(Duration::ZERO)
                .map_err(|err| HarnessError::Agent(err.to_string()));
        }
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(rebound_events) = self.maybe_rebind()? {
                return Ok(Some(rebound_events));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let slice = remaining.min(Duration::from_millis(50));
            match self
                .sub
                .next_timeout(slice)
                .map_err(|err| HarnessError::Agent(err.to_string()))?
            {
                Some(events) => return Ok(Some(events)),
                None if Instant::now() >= deadline => return Ok(None),
                None => {}
            }
        }
    }
}

pub struct ConversationLiveStream {
    bundle: AgentPluginBundle,
    tracker: Arc<ConversationSessionTracker>,
    inner: Mutex<(u64, String, ModelStreamSubscription)>,
}

impl ConversationLiveStream {
    fn refresh_if_rebound(&self) -> Option<LiveModelStreamEvent> {
        let (next_gen, next_sid, _) = self.tracker.current_snapshot();
        let mut guard = self.inner.lock().ok()?;
        if guard.0 == next_gen && guard.1 == next_sid {
            return guard.2.try_recv();
        }
        if let Some(tail) = guard.2.try_recv() {
            return Some(tail);
        }
        let next_sub = self.bundle.model.subscribe_live(&next_sid);
        guard.0 = next_gen;
        guard.1 = next_sid;
        guard.2 = next_sub;
        guard.2.try_recv()
    }

    pub fn try_recv(&self) -> Option<LiveModelStreamEvent> {
        self.refresh_if_rebound()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<LiveModelStreamEvent> {
        if let Some(ev) = self.refresh_if_rebound() {
            return Some(ev);
        }
        if timeout.is_zero() {
            return None;
        }
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(ev) = self.refresh_if_rebound() {
                return Some(ev);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let slice = remaining.min(Duration::from_millis(50));
            let maybe_ev = self
                .inner
                .lock()
                .ok()
                .and_then(|guard| guard.2.recv_timeout(slice));
            if let Some(ev) = maybe_ev {
                return Some(ev);
            }
            if Instant::now() >= deadline {
                return None;
            }
        }
    }
}

pub struct ConversationStreamHandle {
    pub durable: ConversationDurableStream,
    pub live: ConversationLiveStream,
    pub tracker: Arc<ConversationSessionTracker>,
}

impl std::fmt::Debug for ConversationStreamHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskStreamHandle")
            .field("active_session_id", &self.tracker.current_session_id())
            .finish_non_exhaustive()
    }
}

/// Incremental stdout/stderr chunk emitted by a live `terminal.exec` invocation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTerminalChunk {
    pub session_id: Option<String>,
    pub call_id: Option<String>,
    pub stream: TerminalStreamKind,
    pub text: String,
    pub elapsed_ms: u64,
}

#[derive(Default)]
struct TerminalStreamBroadcaster {
    next_id: AtomicU64,
    subscribers: Mutex<BTreeMap<u64, mpsc::Sender<LiveTerminalChunk>>>,
}

impl TerminalStreamBroadcaster {
    fn new() -> Self {
        Self::default()
    }

    fn subscribe(self: &Arc<Self>) -> TerminalStreamSubscription {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        if let Ok(mut guard) = self.subscribers.lock() {
            guard.insert(id, tx);
        }
        TerminalStreamSubscription {
            id,
            receiver: rx,
            broadcaster: Arc::clone(self),
        }
    }

    fn publish(&self, chunk: LiveTerminalChunk) {
        if let Ok(mut guard) = self.subscribers.lock() {
            guard.retain(|_, tx| tx.send(chunk.clone()).is_ok());
        }
    }

    fn unsubscribe(&self, id: u64) {
        if let Ok(mut guard) = self.subscribers.lock() {
            guard.remove(&id);
        }
    }
}

/// Live broadcast subscription for incremental `terminal.exec` stdout/stderr chunks.
pub struct TerminalStreamSubscription {
    id: u64,
    receiver: mpsc::Receiver<LiveTerminalChunk>,
    broadcaster: Arc<TerminalStreamBroadcaster>,
}

impl TerminalStreamSubscription {
    pub fn recv_timeout(&self, timeout: Duration) -> Option<LiveTerminalChunk> {
        self.receiver.recv_timeout(timeout).ok()
    }

    pub fn try_recv(&self) -> Option<LiveTerminalChunk> {
        self.receiver.try_recv().ok()
    }
}

impl Drop for TerminalStreamSubscription {
    fn drop(&mut self) {
        self.broadcaster.unsubscribe(self.id);
    }
}

impl std::fmt::Debug for TerminalStreamSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalStreamSubscription")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Inputs that hooks changed, by the approval request they wait on.
type ProfilePromptMetaMap = Arc<RwLock<BTreeMap<String, (LiliaMode, Vec<String>)>>>;

/// Single source of truth for resolving active provider, model, protocol family,
/// Plan Mode state, and cache-ordered static system segments across main turns,
/// session forks/rebinds, subagents, and desktop UI inspection.
pub(crate) struct PromptResolver {
    model: ModelGateway,
    profile_prompt_meta: ProfilePromptMetaMap,
    profile_providers: Arc<Mutex<BTreeMap<String, String>>>,
    profile_models: Arc<Mutex<BTreeMap<String, String>>>,
    provider_models: Arc<Mutex<BTreeMap<String, String>>>,
    provider_protocols: Arc<Mutex<BTreeMap<String, String>>>,
    conversation_overrides: Arc<ConversationModelSettingsRegistry>,
    plan_modes: Arc<PlanModeRegistry>,
}

impl PromptResolver {
    pub(crate) fn is_plan_mode_enabled(
        &self,
        conversation_id: &lilia_contracts::ConversationId,
    ) -> bool {
        self.plan_modes.is_enabled(conversation_id)
    }

    fn default_provider_id(&self) -> Option<String> {
        let registered = self.model.list_provider_ids();
        let current = self.model.default_provider();
        if !current.is_empty() && registered.iter().any(|existing| existing == &current) {
            return Some(current);
        }
        registered.into_iter().next()
    }

    fn active_default_model(&self) -> Option<String> {
        let provider_id = self.default_provider_id()?;
        self.provider_models
            .lock()
            .ok()
            .and_then(|guard| guard.get(&provider_id).cloned())
    }

    fn effective_provider_for_profile(&self, profile_id: &str) -> Option<String> {
        let configured = self
            .profile_providers
            .lock()
            .ok()
            .and_then(|guard| guard.get(profile_id).cloned())
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty() && p != "lilia.provider.default");
        if let Some(pid) = configured
            && self
                .model
                .list_provider_ids()
                .iter()
                .any(|registered| registered == &pid)
        {
            return Some(pid);
        }
        self.default_provider_id()
    }

    fn protocol_for_provider(&self, provider_id: &str) -> Option<String> {
        self.provider_protocols
            .lock()
            .ok()
            .and_then(|guard| guard.get(provider_id.trim()).cloned())
    }

    fn effective_protocol_for_profile(&self, profile_id: &str) -> Option<String> {
        let provider_id = self.effective_provider_for_profile(profile_id)?;
        self.protocol_for_provider(&provider_id)
    }

    fn effective_model_for_profile(&self, profile_id: &str) -> Option<String> {
        let profile_model = self
            .profile_models
            .lock()
            .ok()
            .and_then(|guard| guard.get(profile_id).cloned())
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty());
        let profile_provider = self
            .profile_providers
            .lock()
            .ok()
            .and_then(|guard| guard.get(profile_id).cloned())
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        let effective_provider = self.effective_provider_for_profile(profile_id);
        let provider_model = effective_provider
            .as_ref()
            .and_then(|pid| {
                self.provider_models
                    .lock()
                    .ok()
                    .and_then(|guard| guard.get(pid).cloned())
            })
            .or_else(|| self.active_default_model());

        let uses_builtin_placeholder = is_builtin_profile_id(profile_id)
            && profile_model.as_deref() == Some("deepseek-chat")
            && profile_provider
                .as_deref()
                .is_none_or(|p| p == "lilia.provider.default");

        if uses_builtin_placeholder {
            provider_model.or(profile_model)
        } else {
            profile_model.or(provider_model)
        }
    }

    pub(crate) fn resolve_effective_provider_and_model(
        &self,
        profile_id: &str,
        conversation_id: Option<&lilia_contracts::ConversationId>,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        let base_id = crate::plan_mode::base_profile_id_for(profile_id);
        let explicit_provider = provider_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                conversation_id
                    .and_then(|tid| self.conversation_overrides.provider_override(tid.as_str()))
            });
        let resolved_provider = explicit_provider
            .clone()
            .or_else(|| self.effective_provider_for_profile(base_id));
        let resolved_model = model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                conversation_id
                    .and_then(|tid| self.conversation_overrides.model_override(tid.as_str()))
            })
            .or_else(|| {
                explicit_provider.as_deref().and_then(|pid| {
                    self.provider_models
                        .lock()
                        .ok()
                        .and_then(|g| g.get(pid).cloned())
                })
            })
            .or_else(|| self.effective_model_for_profile(base_id));
        (resolved_provider, resolved_model)
    }

    pub(crate) fn resolve_prompt_target(
        &self,
        profile_id: &str,
        conversation_id: Option<&lilia_contracts::ConversationId>,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> ResolvedPromptTarget {
        let base_id = crate::plan_mode::base_profile_id_for(profile_id);
        let (mode, user_custom_instructions) = self
            .profile_prompt_meta
            .read()
            .ok()
            .and_then(|guard| {
                guard
                    .get(base_id)
                    .or_else(|| guard.get(profile_id))
                    .cloned()
            })
            .unwrap_or_else(|| {
                (
                    builtin_mode_for_profile_id(base_id).unwrap_or(LiliaMode::Standard),
                    Vec::new(),
                )
            });
        let (resolved_provider, resolved_model_opt) = self.resolve_effective_provider_and_model(
            profile_id,
            conversation_id,
            provider_override,
            model_override,
        );
        let resolved_model = resolved_model_opt.unwrap_or_else(|| "deepseek-chat".to_owned());
        let resolved_protocol = resolved_provider
            .as_deref()
            .and_then(|pid| self.protocol_for_provider(pid))
            .or_else(|| self.effective_protocol_for_profile(base_id))
            .unwrap_or_else(|| "openai.chat-completions".to_owned());
        let plan_mode = conversation_id.is_some_and(|tid| self.plan_modes.is_enabled(tid));
        ResolvedPromptTarget {
            mode,
            profile_id: base_id.to_owned(),
            provider_id: resolved_provider,
            model_id: resolved_model,
            protocol_family: resolved_protocol,
            user_custom_instructions,
            plan_mode,
        }
    }

    fn prefix_order_for_target(&self, target: &ResolvedPromptTarget) -> LiliaContextPrefixOrder {
        let mut order = LiliaContextPrefixOrder::new();
        for seg in assemble_static_system_segments(
            target.mode,
            &target.model_id,
            &target.protocol_family,
            &target.user_custom_instructions,
            cfg!(target_os = "windows"),
        ) {
            order.push_segment(seg);
        }
        order
    }

    pub(crate) fn static_system_instructions_for_target(
        &self,
        target: &ResolvedPromptTarget,
    ) -> Vec<String> {
        self.prefix_order_for_target(target)
            .ordered_system_instructions()
    }

    pub(crate) fn system_injections_for_target(
        &self,
        target: &ResolvedPromptTarget,
    ) -> Vec<AgentMessageContextInjection> {
        self.prefix_order_for_target(target)
            .to_message_context_injections()
    }
}

/// Stored in the summaries, whose version has to be raised when [`Self::of`] tells something else.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ScannedSession {
    pub session_id: String,
    pub open_turns: Vec<String>,
    pub state: Option<crate::ConversationRunState>,
    pub subagents: crate::subagent_run::ScannedSubagents,
}

impl ScannedSession {
    pub(crate) fn of(session: &AgentSession) -> Self {
        Self {
            session_id: session.session_id.clone(),
            open_turns: crate::session_store::detect_interrupted_turns(session),
            state: crate::ConversationRunState::from_session(session),
            subagents: crate::subagent_run::ScannedSubagents::of(session),
        }
    }
}

type RecoveryListener =
    Arc<dyn Fn(&lilia_contracts::ConversationId) -> Result<(), HarnessError> + Send + Sync>;

/// What the database did not give at startup.
#[derive(Default)]
pub(crate) struct MissedAtStartup {
    pub sessions: HashSet<String>,
    /// The logs of subagents, by the session that may still get their results.
    pub subagents: HashMap<String, Vec<String>>,
}

#[derive(Default)]
pub(crate) struct SessionScan {
    pub sessions: Vec<ScannedSession>,
    pub failed: Vec<(String, HarnessError)>,
}

/// More may work at the same time. Those that were not used last are read again.
const SESSIONS_IN_MEMORY: usize = 16;

/// In-process Mutsuki AgentKit engine backed by [`HostRuntime`] + [`AgentPluginBundle`]
/// and durable [`SqliteSessionPersistence`].
pub struct LiliaAgentEngine {
    runtime: HostRuntime,
    bundle: AgentPluginBundle,
    persistence: Arc<SqliteSessionPersistence>,
    missed_at_startup: Mutex<MissedAtStartup>,
    recovery_listener: Mutex<Option<RecoveryListener>>,
    scope_manager: PluginScopeManager,
    root_scope: ScopeId,
    extensions: ExtensionSources,
    workspace_root: Option<PathBuf>,
    workspace_resolver: Option<Arc<dyn WorkspaceResolver>>,
    plugins_root: Option<PathBuf>,
    browser_sessions: Arc<BrowserSessionManager>,
    mcp: Arc<McpDirectories>,
    lsp_manager: Arc<LspManager>,
    web_search_config: Arc<RwLock<WebSearchConfig>>,
    terminal_execution_tracker: Arc<TerminalExecutionTracker>,
    agent_processes: AgentProcessManager,
    command_isolation: Arc<CommandIsolationStore>,
    terminal_stream_broadcaster: Arc<TerminalStreamBroadcaster>,
    pty_sessions: Arc<PtySessionManager>,
    terminal_service: Arc<LiliaPtyTerminalService>,
    creator_plugin_runtime: Arc<CreatorPluginRuntime>,
    subagent_manager: Arc<SubagentManager>,
    todos: Arc<TodoStore>,
    run_states: Arc<crate::ConversationRunStates>,
    conversation_stops: ConversationStops,
    conversation_turns: Arc<ConversationTurns>,
    checkpoint_store: Arc<WorkspaceCheckpointStore>,
    memory_service: Option<Arc<MemoryService>>,
    profiles_with_memories: ProfilesWithMemories,
    workspace_config: Option<WorkspacePluginConfig>,
    plan_modes: Arc<PlanModeRegistry>,
    permission_modes: Arc<PermissionModeRegistry>,
    product_store: Option<Arc<SqliteProductStore>>,
    subagent_parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
    mounted_context_providers: Arc<RwLock<BTreeSet<String>>>,
    profile_prompt_meta: ProfilePromptMetaMap,
    profile_models: Arc<Mutex<BTreeMap<String, String>>>,
    profile_providers: Arc<Mutex<BTreeMap<String, String>>>,
    profile_max_steps: Mutex<BTreeMap<String, u32>>,
    profile_permission_modes: Mutex<BTreeMap<String, LiliaPermissionMode>>,
    provider_models: Arc<Mutex<BTreeMap<String, String>>>,
    provider_remote_flags: Arc<Mutex<BTreeMap<String, bool>>>,
    provider_protocols: Arc<Mutex<BTreeMap<String, String>>>,
    prompt_resolver: Arc<PromptResolver>,
    provider_context_windows: Arc<Mutex<BTreeMap<String, u64>>>,
    provider_model_limits: Arc<Mutex<BTreeMap<String, BTreeMap<String, LiliaModelLimits>>>>,
    session_context_anchors: Arc<Mutex<HashMap<String, StepContextAnchor>>>,
    provider_proxies: Mutex<BTreeMap<String, String>>,
    provider_bridges: Mutex<BTreeMap<String, Arc<LocalProxyBridge>>>,
    retired_bridges: Mutex<Vec<Arc<LocalProxyBridge>>>,
    pending_denials: PendingDenials,
    judged_calls: Arc<JudgedCalls>,
    taken_answers: TakenAnswers,
    task_tools: Option<TaskTools>,
    active_session_skills: Arc<Mutex<HashMap<String, Vec<String>>>>,
    unsaved_files: UnsavedFiles,
    _skill_watcher: Option<SkillDirectoryWatcher>,
    conversation_overrides: Arc<ConversationModelSettingsRegistry>,
    turn_timeout: Duration,
    next_task_seq: AtomicU64,
    session_turn_locks: SessionTurnLocks,
    settled_turns: SettledTurns,
    conversation_stream_hub: Arc<ConversationLiveStreamHub>,
    adapter_middleware: AdapterMiddlewareContext,
    active_tasks: Mutex<BTreeMap<String, Vec<TaskHandle>>>,
    tool_router: Arc<HookInterceptingToolRunner>,
    active_turn_ids: Arc<Mutex<BTreeMap<String, String>>>,
    cancel_generations: Arc<Mutex<BTreeMap<String, u64>>>,
    cancel_notify: Arc<tokio::sync::Notify>,
}

/// What stands for the results of the calls that an ended turn left open.
#[derive(Clone, Copy)]
struct OpenCallResults<'a> {
    begun: &'a str,
    never_begun: &'a str,
}

impl<'a> OpenCallResults<'a> {
    fn all(reason: &'a str) -> Self {
        Self {
            begun: reason,
            never_begun: reason,
        }
    }
}

impl LiliaAgentEngine {
    pub fn boot(config: LiliaAgentEngineConfig) -> Result<Self, HarnessError> {
        let persistence = Arc::new(SqliteSessionPersistence::open(&config.writer)?);
        let sessions_db_path = persistence.path().to_path_buf();
        let sessions = SessionStore::on_demand(persistence.clone(), SESSIONS_IN_MEMORY)
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;

        let profiles = if config.profiles.is_empty() {
            let mut compiled = Vec::with_capacity(LiliaMode::ALL.len());
            for mode in LiliaMode::ALL {
                let spec = LiliaProfileSpec::default_for_mode(mode);
                compiled.push(
                    spec.compile_agent_profile()
                        .map_err(|err| HarnessError::Profile(err.message))?,
                );
            }
            compiled
        } else {
            config.profiles.clone()
        };

        let default_model = config
            .default_model
            .clone()
            .or_else(|| {
                profiles
                    .first()
                    .and_then(|profile| profile.adapters.first())
                    .map(|adapter| adapter.model.clone())
            })
            .unwrap_or_else(|| "deepseek-chat".to_owned());

        let default_provider_id = config.default_provider_id.clone().or_else(|| {
            config.providers.iter().find_map(|provider| {
                let (pid, _, set_as_default) = provider_meta(provider);
                set_as_default.then_some(pid)
            })
        });

        let model = match default_provider_id {
            Some(ref id) => ModelGateway::with_default_provider(id.clone()),
            None => ModelGateway::default(),
        };

        let (scope_manager, root_scope) = match (config.scope_manager, config.root_scope) {
            (Some(manager), Some(root)) => (manager, root),
            (Some(manager), None) => {
                let root = manager
                    .scope_builder("lilia.harness.root", 1, PluginLifetime::Application)
                    .activate_blocking(Duration::from_secs(5))
                    .map_err(|err| HarnessError::Runtime(format!("{err:?}")))?;
                (manager, root)
            }
            (None, _) => {
                let manager = PluginScopeManager::new();
                let root = manager
                    .scope_builder("lilia.harness.root", 1, PluginLifetime::Application)
                    .activate_blocking(Duration::from_secs(5))
                    .map_err(|err| HarnessError::Runtime(format!("{err:?}")))?;
                (manager, root)
            }
        };

        let lilia_home = config
            .lilia_home
            .clone()
            .unwrap_or_else(|| default_lilia_home(&sessions_db_path));
        let browser_artifacts_dir = config
            .browser_artifacts_dir
            .clone()
            .unwrap_or_else(|| default_browser_artifacts_dir(&sessions_db_path));
        std::fs::create_dir_all(&browser_artifacts_dir)?;
        let browser_sessions = Arc::new(match config.browser_backend.clone() {
            Some(backend) => {
                BrowserSessionManager::with_artifacts_root(backend, &browser_artifacts_dir)
            }
            None => BrowserSessionManager::native_or_unavailable_with_profile(
                &browser_artifacts_dir,
                config.browser_user_data_dir.clone(),
            ),
        });
        let session_workspace_overrides = config
            .session_workspace_overrides
            .clone()
            .unwrap_or_default();
        let effective_workspace_resolver: Option<Arc<dyn WorkspaceResolver>> =
            match config.workspace_resolver.clone() {
                Some(resolver) => Some(resolver),
                None => config.workspace_root.clone().map(|root| {
                    Arc::new(OverrideStaticWorkspaceResolver {
                        root,
                        max_read_bytes: config.max_read_bytes,
                        overrides: session_workspace_overrides.clone(),
                    }) as Arc<dyn WorkspaceResolver>
                }),
            };
        let checkpoint_store = Arc::new(WorkspaceCheckpointStore::from_lilia_home(&lilia_home));
        let interrupted_undos = checkpoint_store.recover();
        let waiting_undos = checkpoint_store.waiting_undos();
        let checkpoints_dir = checkpoint_store.root_dir().to_path_buf();
        std::thread::spawn(move || {
            WorkspaceCheckpointStore::remove_stale_files(&checkpoints_dir, STALE_TMP_AGE);
        });
        let projects = Arc::new(SessionProjects {
            workspace_root: config.workspace_root.clone(),
            store: config.product_store.clone(),
            parent_sessions: config.subagent_parent_sessions.clone(),
            overrides: session_workspace_overrides.clone(),
        });
        let mcp = McpDirectories::new(McpSources {
            lilia_home: lilia_home.clone(),
            resolver: effective_workspace_resolver.clone(),
            projects: Arc::clone(&projects),
        });
        let lsp_manager = LspManager::from_lilia_home(&lilia_home)
            .unwrap_or_else(|_| LspManager::with_defaults())
            .with_permission({
                let (lilia_home, projects) = (lilia_home.clone(), Arc::clone(&projects));
                move |directory| {
                    projects.of_directory(directory).is_some_and(|project| {
                        ProjectConsent::new(&lilia_home, project).code_hints() == Some(true)
                    })
                }
            });
        let lsp_manager = Arc::new(lsp_manager);
        let terminal_execution_tracker = Arc::new(TerminalExecutionTracker::new());
        let agent_processes = AgentProcessManager::new();
        let command_isolation = Arc::new(CommandIsolationStore::open(&lilia_home)?);
        let terminal_stream_broadcaster = Arc::new(TerminalStreamBroadcaster::new());
        let pty_sessions = Arc::new(PtySessionManager::new());
        let terminal_service = Arc::new(LiliaPtyTerminalService::new(Arc::clone(&pty_sessions)));
        let creator_plugin_runtime = Arc::new(CreatorPluginRuntime::new());
        let web_plugin_config = config.web_plugin_config.clone().unwrap_or_else(|| {
            let paths = LiliaDataPaths::from_home(&lilia_home);
            let search = load_web_search_config(&paths).unwrap_or_default();
            WebPluginConfig::new().with_search_config(search)
        });
        let web_plugin_config =
            if web_plugin_config.browser_fallback().is_none() && browser_sessions.is_available() {
                let policy = web_plugin_config.ssrf_policy();
                let sessions = Arc::clone(&browser_sessions);
                web_plugin_config.with_browser_fallback(Arc::new(move |url| {
                    render_page_text_with_browser(&sessions, policy, url)
                }))
            } else {
                web_plugin_config
            };
        let web_search_config = web_plugin_config.shared_search_config();
        let plan_modes = match config.plan_modes.clone() {
            Some(registry) => registry,
            None => {
                let plan_modes_path = default_plan_modes_path(&sessions_db_path);
                Arc::new(PlanModeRegistry::open(plan_modes_path)?)
            }
        };
        let permission_modes = match config.permission_modes.clone() {
            Some(registry) => registry,
            None => {
                let permission_modes_path = default_permission_modes_path(&sessions_db_path);
                let permission_rules_path =
                    default_permission_rules_path(&lilia_home, &sessions_db_path);
                Arc::new(PermissionModeRegistry::open_with_rules(
                    permission_modes_path,
                    permission_rules_path,
                )?)
            }
        };
        permission_modes.set_user_plugins(&creator_plugin_runtime);
        let conversation_overrides_path =
            default_conversation_overrides_path(&lilia_home, &sessions_db_path);
        let todos = Arc::new(TodoStore::open(
            conversation_overrides_path.with_file_name("task_todos.json"),
        )?);
        let conversation_overrides = Arc::new(ConversationModelSettingsRegistry::open(
            conversation_overrides_path,
        )?);
        let has_workspace = config.workspace_root.is_some() || config.workspace_resolver.is_some();
        let has_memory_context = config.memory_service.is_some() && config.product_store.is_some();
        let task_tools = config.product_service.clone().map(|service| {
            let store = config.product_store.clone();
            let parents = config.subagent_parent_sessions.clone();
            let workspaces = config.workspace_resolver.clone();
            TaskTools {
                service,
                commits: Arc::new(move |session_id: &str| {
                    let workspace = workspaces.as_ref()?.resolve_workspace(Some(session_id));
                    git_head_commit(&workspace.ok()?)
                }),
                scopes: Arc::new(move |session_id: &str| {
                    let Some(store) = &store else {
                        return Ok(None);
                    };
                    let main_session = main_session_of(parents.as_ref(), session_id);
                    let Some(id) = store.find_conversation_by_session(&main_session)? else {
                        return Ok(None);
                    };
                    let mut scope = TaskScope::from(&store.get_conversation(&id)?);
                    // A subagent only reads the principles and diagrams of the project.
                    if main_session != session_id {
                        scope.task_id = None;
                    }
                    Ok(Some(scope))
                }),
            }
        });

        let tools = ToolRegistry::default();
        if has_workspace {
            for descriptor in lilia_plugin_workspace::tool_descriptors()
                .into_iter()
                .chain(lilia_plugin_coding::tool_descriptors())
                .chain(lilia_plugin_terminal::tool_descriptors())
            {
                tools
                    .register(descriptor)
                    .map_err(|err| HarnessError::Agent(err.message))?;
            }
        }
        if config.plugins_root.is_some() {
            for descriptor in lilia_plugin_creator::tool_descriptors() {
                tools
                    .register(descriptor)
                    .map_err(|err| HarnessError::Agent(err.message))?;
            }
        }
        // Always register browser & web tools at boot regardless of initial_mode so switching
        // Minimal -> Standard/Code/Creator immediately exposes them via profile allowlist filtering.
        for descriptor in lilia_plugin_browser::tool_descriptors() {
            tools
                .register(descriptor)
                .map_err(|err| HarnessError::Agent(err.message))?;
        }
        for descriptor in lilia_plugin_web::tool_descriptors() {
            tools
                .register(descriptor)
                .map_err(|err| HarnessError::Agent(err.message))?;
        }
        for descriptor in lilia_plugin_extensions::skill_tool_descriptors() {
            tools
                .register(descriptor)
                .map_err(|err| HarnessError::Agent(err.message))?;
        }
        for descriptor in lilia_plugin_mcp::builtin_tool_descriptors() {
            tools
                .register(descriptor)
                .map_err(|err| HarnessError::Agent(err.message))?;
        }
        for descriptor in lilia_plugin_ptc::tool_descriptors() {
            tools
                .register(descriptor)
                .map_err(|err| HarnessError::Agent(err.message))?;
        }
        for descriptor in subagent_tool_descriptors() {
            tools
                .register(descriptor)
                .map_err(|err| HarnessError::Agent(err.message))?;
        }
        if has_memory_context {
            for descriptor in memory_tool_descriptors() {
                tools
                    .register(descriptor)
                    .map_err(|err| HarnessError::Agent(err.message))?;
            }
        }
        if task_tools.is_some() {
            for descriptor in lilia_plugin_project::tool_descriptors() {
                tools
                    .register(descriptor)
                    .map_err(|err| HarnessError::Agent(err.message))?;
            }
        }
        tools
            .register(todo_tool_descriptor())
            .map_err(|err| HarnessError::Agent(err.message))?;
        tools
            .register(ask_user_tool_descriptor())
            .map_err(|err| HarnessError::Agent(err.message))?;
        tools
            .register(submit_plan_tool_descriptor())
            .map_err(|err| HarnessError::Agent(err.message))?;

        // Mutsuki's ToolRouter captures `requires_protocol(...)` from `ToolRegistry` at boot.
        // Register non-profile-exposed route anchors for dynamic tool protocols (MCP and
        // Creator user plugins) so tools connected/reloaded after boot can route cleanly.
        tools
            .register(AgentToolDescriptor::new(
                format!("{INTERNAL_ROUTE_ANCHOR_PREFIX}mcp"),
                MCP_TOOL_PROTOCOL,
                "Internal protocol route anchor for dynamically discovered MCP tools",
            ))
            .map_err(|err| HarnessError::Agent(err.message))?;
        tools
            .register(AgentToolDescriptor::new(
                format!("{INTERNAL_ROUTE_ANCHOR_PREFIX}user_plugin"),
                USER_PLUGIN_TOOL_PROTOCOL,
                "Internal protocol route anchor for dynamically reloaded user plugins",
            ))
            .map_err(|err| HarnessError::Agent(err.message))?;

        let bundle = AgentPluginBundle {
            agent_loop: AgentLoop::default().with_default_model(default_model),
            model,
            sessions,
            tools,
            ..Default::default()
        };

        let mut mounted_context_providers = BTreeSet::new();
        if has_workspace {
            mounted_context_providers.insert(CONTEXT_PROVIDER_ID.to_owned());
            mounted_context_providers.insert(TREE_CONTEXT_PROVIDER_ID.to_owned());
            mounted_context_providers.insert(CODING_CONTEXT_PROVIDER_ID.to_owned());
        }
        let mut user_context_providers: Vec<String> = Vec::new();
        if let Some(plugins_root) = &config.plugins_root {
            mounted_context_providers.insert(CREATOR_CONTEXT_PROVIDER_ID.to_owned());
            let record = PluginRecord::new(&config.writer);
            let installed = lilia_plugin_creator::list_user_plugins(plugins_root, &record);
            for summary in installed.unwrap_or_default() {
                if !summary.valid {
                    continue;
                }
                let Ok(manifest) =
                    lilia_plugin_creator::read_plugin_manifest(plugins_root, &summary.plugin_id)
                else {
                    continue;
                };
                // The plugin may be loaded later. Until then no profile asks these.
                for provider in manifest.context_providers {
                    let provider = provider.trim();
                    if !provider.is_empty() && mounted_context_providers.insert(provider.to_owned())
                    {
                        user_context_providers.push(provider.to_owned());
                    }
                }
            }
        }
        mounted_context_providers.insert(BROWSER_CONTEXT_PROVIDER_ID.to_owned());
        mounted_context_providers.insert(SKILLS_CONTEXT_PROVIDER_ID.to_owned());
        mounted_context_providers.insert(SKILLS_ACTIVE_CONTEXT_PROVIDER_ID.to_owned());
        if has_memory_context {
            mounted_context_providers.insert(MEMORY_CONTEXT_PROVIDER_ID.to_owned());
        }
        if task_tools.is_some() {
            mounted_context_providers.insert(TASK_CONTEXT_PROVIDER_ID.to_owned());
        }

        let mounted_context_providers = Arc::new(RwLock::new(mounted_context_providers));

        let profiles_with_memories = ProfilesWithMemories::default();
        let mut initial_profile_prompt_meta = BTreeMap::new();
        let mut initial_profile_models = BTreeMap::new();
        let mut initial_profile_providers = BTreeMap::new();
        {
            let mounted_guard = mounted_context_providers.read().map_err(|_| {
                HarnessError::Runtime("mounted_context_providers lock poisoned".into())
            })?;
            for profile in &profiles {
                let mut effective = filter_profile_context_providers(profile, &mounted_guard, &[]);
                profiles_with_memories.take_from(&mut effective);
                bundle
                    .configure_profile(&effective)
                    .map_err(|err| HarnessError::Profile(err.message))?;
                if let Some(mode) = builtin_mode_for_profile_id(&effective.profile_id) {
                    initial_profile_prompt_meta
                        .insert(effective.profile_id.clone(), (mode, Vec::new()));
                }
                if let Some(model_trimmed) = effective
                    .adapters
                    .first()
                    .map(|a| a.model.trim().to_owned())
                    .filter(|m| !m.is_empty())
                {
                    initial_profile_models.insert(effective.profile_id.clone(), model_trimmed);
                }
                if let Some(provider_trimmed) = effective
                    .adapters
                    .first()
                    .map(|a| a.provider_instance_id.trim().to_owned())
                    .filter(|p| !p.is_empty())
                {
                    initial_profile_providers
                        .insert(effective.profile_id.clone(), provider_trimmed);
                }
            }
        }
        let profile_prompt_meta = Arc::new(RwLock::new(initial_profile_prompt_meta));
        let profile_models = Arc::new(Mutex::new(initial_profile_models));
        let profile_providers = Arc::new(Mutex::new(initial_profile_providers));

        let prompt_tools = public_ordered_tools(&bundle.tools);
        if !prompt_tools.is_empty() {
            bundle.context.set_tools(prompt_tools.clone());
        }

        let mut initial_provider_models = BTreeMap::new();
        let mut initial_provider_remote_flags = BTreeMap::new();
        let mut initial_provider_protocols = BTreeMap::new();
        let mut initial_provider_context_windows = BTreeMap::new();
        let mut initial_provider_model_limits = BTreeMap::new();
        let mut initial_provider_proxies = BTreeMap::new();
        let mut initial_provider_bridges = BTreeMap::new();
        let pending_denials: PendingDenials = Arc::new(Mutex::new(HashMap::new()));
        let session_context_anchors: Arc<Mutex<HashMap<String, StepContextAnchor>>> =
            Arc::new(Mutex::new(HashMap::new()));
        for provider_cfg in &config.providers {
            let (pid, model_opt, _) = provider_meta(provider_cfg);
            initial_provider_remote_flags
                .insert(pid.clone(), provider_is_real_remote(provider_cfg));
            initial_provider_protocols.insert(pid.clone(), provider_protocol_hint(provider_cfg));
            if let Some(model_name) = model_opt {
                initial_provider_models.insert(pid.clone(), model_name);
            }
            let (_, _, proxy_opt, _, cw_opt, limits) = unwrap_provider_options(provider_cfg);
            if let Some(cw) = cw_opt.filter(|v| *v > 0) {
                initial_provider_context_windows.insert(pid.clone(), cw);
            }
            if !limits.is_empty() {
                initial_provider_model_limits.insert(pid.clone(), limits);
            }
            if let Some(proxy) = proxy_opt {
                initial_provider_proxies.insert(pid.clone(), proxy);
            }
        }

        let provider_models = Arc::new(Mutex::new(initial_provider_models));
        let provider_remote_flags = Arc::new(Mutex::new(initial_provider_remote_flags));
        let provider_protocols = Arc::new(Mutex::new(initial_provider_protocols));
        let provider_context_windows = Arc::new(Mutex::new(initial_provider_context_windows));
        let provider_model_limits = Arc::new(Mutex::new(initial_provider_model_limits));
        let conversation_stream_hub = Arc::new(ConversationLiveStreamHub::new());
        for (conversation_id, not_brought_back) in interrupted_undos {
            let note = WaitingNote {
                text: interrupted_undo_note(&not_brought_back),
                told: None,
            };
            conversation_stream_hub.note_when_opened(conversation_id, note);
        }
        for (conversation_id, folder, told) in waiting_undos {
            let note = WaitingNote {
                text: format!(
                    "上次还原没有完成，因为找不到项目文件夹（{}）。文件夹放回原来的位置后，重新启动就会让文件回到还原之前的样子",
                    folder.display()
                ),
                told: Some(told),
            };
            conversation_stream_hub.note_when_opened(conversation_id, note);
        }
        let adapter_middleware = AdapterMiddlewareContext::new(
            Arc::clone(&pending_denials),
            Arc::clone(&session_context_anchors),
            Arc::clone(&provider_protocols),
            Arc::clone(&provider_context_windows),
            Arc::clone(&provider_model_limits),
            Arc::clone(&conversation_overrides),
            config.product_store.clone(),
            config.subagent_parent_sessions.clone(),
            Arc::clone(&conversation_stream_hub),
            ToolMediaSources::new(
                Arc::clone(&browser_sessions),
                effective_workspace_resolver.clone(),
            ),
            Arc::clone(&mcp),
        );
        for provider_cfg in &config.providers {
            let (pid, _, _) = provider_meta(provider_cfg);
            let (provider, bridge_opt) =
                build_model_provider(provider_cfg, &prompt_tools, &adapter_middleware)?;
            if let Some(bridge) = bridge_opt {
                initial_provider_bridges.insert(pid, bridge);
            }
            bundle.model.register(provider);
        }
        let prompt_resolver = Arc::new(PromptResolver {
            model: bundle.model.clone(),
            profile_prompt_meta: Arc::clone(&profile_prompt_meta),
            profile_providers: Arc::clone(&profile_providers),
            profile_models: Arc::clone(&profile_models),
            provider_models: Arc::clone(&provider_models),
            provider_protocols: Arc::clone(&provider_protocols),
            conversation_overrides: Arc::clone(&conversation_overrides),
            plan_modes: Arc::clone(&plan_modes),
        });
        let active_turn_ids: Arc<Mutex<BTreeMap<String, String>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let cancel_generations: Arc<Mutex<BTreeMap<String, u64>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let cancel_notify = Arc::new(tokio::sync::Notify::new());
        let hook_messages = ScopedHookMessageBuffer::new();
        let active_session_skills: Arc<Mutex<HashMap<String, Vec<String>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let judged_calls = Arc::<JudgedCalls>::default();
        let settled_turns = SettledTurns::default();
        let session_turn_locks = SessionTurnLocks::default();
        let unsaved_files = UnsavedFiles::default();
        let deferred = Arc::new(DeferredHostClient::new("lilia.harness.agent"));
        let client: RuntimeClientRef = deferred.clone();
        let recorder = Arc::new(ChangeRecorder {
            checkpoint_store: Arc::clone(&checkpoint_store),
            workspace_root: config.workspace_root.clone(),
            workspace_resolver: effective_workspace_resolver.clone(),
            active_turn_ids: Arc::clone(&active_turn_ids),
            subagent_turns: Mutex::default(),
            product_store: config.product_store.clone(),
            subagent_parent_sessions: config.subagent_parent_sessions.clone(),
        });
        let extensions = ExtensionSources {
            lilia_home: lilia_home.clone(),
            user_home: config.user_home.clone(),
            prompt_evaluator: Some(model_prompt_evaluator(
                bundle.model.clone(),
                Arc::clone(&provider_models),
            )),
            projects,
            recorder: Arc::clone(&recorder),
            hook_effects: Arc::default(),
        };
        let hook_bridge = Arc::new(HarnessPtcHookBridge {
            extensions: extensions.clone(),
            recorder: Arc::clone(&recorder),
            hook_messages: hook_messages.clone(),
            running_calls: Mutex::default(),
            plan_modes: Arc::clone(&plan_modes),
            permission_modes: Arc::clone(&permission_modes),
            tool_registry: bundle.tools.clone(),
            active_session_skills: Arc::clone(&active_session_skills),
            unsaved_files: unsaved_files.clone(),
            product_store: config.product_store.clone(),
            subagent_parent_sessions: config.subagent_parent_sessions.clone(),
        });
        let mut subagent_mgr = SubagentManager::new(
            client.clone(),
            bundle.sessions.clone(),
            bundle.agent_loop.clone(),
            bundle.tools.clone(),
            bundle.model.clone(),
            Arc::clone(&provider_models),
            Arc::clone(&terminal_execution_tracker),
            config.turn_timeout,
        )
        .with_tool_hook(Arc::clone(&hook_bridge) as Arc<dyn SubagentToolHook>)
        .with_extension_sources(extensions.clone())
        .with_conversation_context(
            config.product_store.clone(),
            Arc::clone(&conversation_overrides),
        )
        .with_permission_modes(Arc::clone(&permission_modes))
        .with_prompt_resolver(Arc::clone(&prompt_resolver))
        .with_answering_models(Arc::clone(&adapter_middleware.answering_models))
        .with_workspace_isolation(
            config.workspace_root.clone(),
            effective_workspace_resolver.clone(),
            session_workspace_overrides,
        )
        .with_active_session_skills(Arc::clone(&active_session_skills))
        .with_mcp(Arc::clone(&mcp))
        .with_task_tools(task_tools.clone());
        if let Some(parent_map) = config.subagent_parent_sessions.as_ref() {
            subagent_mgr = subagent_mgr.with_parent_sessions(Arc::clone(parent_map));
        }
        let subagent_manager = Arc::new(subagent_mgr);
        let has_plugins_root = config.plugins_root.is_some();
        let has_context_plugins = true;
        let manifests: Vec<_> = bundle
            .manifests()
            .into_iter()
            .filter(|manifest| {
                !(has_context_plugins
                    && manifest.plugin_id.as_str() == UNINJECTED_CONTEXT_COLLECT_PLUGIN_ID)
            })
            .collect();
        let mut bootstrapper = RuntimeBootstrapper::new();
        let tool_router = Arc::new(HookInterceptingToolRunner::new(
            bundle.runtime_runner(AgentRuntimeRunner::Tool, client.clone()),
            client.clone(),
            extensions.clone(),
            Arc::clone(&recorder),
            hook_messages.clone(),
            Arc::clone(&lsp_manager),
            Arc::clone(&plan_modes),
            Arc::clone(&permission_modes),
            bundle.tools.clone(),
            Arc::clone(&active_session_skills),
            Arc::clone(&judged_calls),
            unsaved_files.clone(),
            config.product_store.clone(),
            config.subagent_parent_sessions.clone(),
        ));
        let conversation_tools = {
            let subagents = Arc::downgrade(&subagent_manager);
            ConversationTools::new(
                client.clone(),
                config.subagent_parent_sessions.clone(),
                recorder,
                Arc::new(move |session_id| {
                    subagents
                        .upgrade()
                        .and_then(|subagents| subagents.cancel_flag(session_id))
                        .is_some_and(|stopped| stopped.load(Ordering::SeqCst))
                }),
            )
        };
        let router_handler = {
            let tool_router = Arc::clone(&tool_router);
            conversation_tools.handler(tool_router.descriptor(), move |ctx, batch| {
                tool_router.run_batch(ctx, batch)
            })
        };
        for manifest in &manifests {
            let mut manifest = manifest.clone();
            replace_descriptor(&mut manifest, router_handler.descriptor());
            bootstrapper.register_manifest(manifest);
        }
        bootstrapper.register_async_handler(router_handler);
        for kind in AgentRuntimeRunner::ALL {
            if has_context_plugins && kind == AgentRuntimeRunner::ContextCollect {
                continue;
            }
            if kind == AgentRuntimeRunner::Tool {
                continue;
            }
            let runner = bundle.runtime_runner(kind, client.clone());
            let runner = if kind == AgentRuntimeRunner::Session {
                Box::new(SessionLogRunner {
                    inner: runner,
                    judged_calls: Arc::clone(&judged_calls),
                    answering_models: Arc::clone(&adapter_middleware.answering_models),
                    settled_turns: Arc::clone(&settled_turns),
                    session_turn_locks: Arc::clone(&session_turn_locks),
                    sessions: bundle.sessions.clone(),
                })
            } else {
                runner
            };
            bootstrapper.register_builtin_runner(runner);
        }
        bootstrapper.register_async_handler(bundle.model_async_handler());

        let mut enabled_plugins: Vec<_> = manifests
            .iter()
            .map(|manifest| manifest.plugin_id.clone())
            .collect();

        let mut workspace_config = None;
        if has_workspace {
            let root_fallback = config
                .workspace_root
                .clone()
                .unwrap_or_else(|| PathBuf::from("."));
            let mut workspace_cfg = WorkspacePluginConfig::new(&root_fallback)
                .with_max_read_bytes(config.max_read_bytes);
            if let Some(user_home) = config.user_home.as_ref() {
                workspace_cfg = workspace_cfg.with_user_home(user_home);
            }
            if let Some(resolver) = effective_workspace_resolver.as_ref() {
                workspace_cfg = workspace_cfg.with_resolver(Arc::clone(resolver));
            }
            workspace_config = Some(workspace_cfg.clone());
            let tools_loaded = conversation_tools.spread(
                lilia_plugin_workspace::tools_plugin(workspace_cfg.clone()).build(),
                WorkspaceToolRunner::new(workspace_cfg.clone()),
            );
            let context_loaded =
                lilia_plugin_workspace::context_plugin(workspace_cfg.clone()).build();
            let tree_context_loaded =
                lilia_plugin_workspace::tree_context_plugin(workspace_cfg).build();
            enabled_plugins.push(tools_loaded.manifest.plugin_id.clone());
            enabled_plugins.push(context_loaded.manifest.plugin_id.clone());
            enabled_plugins.push(tree_context_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(tools_loaded);
            bootstrapper.register_loaded_plugin(context_loaded);
            bootstrapper.register_loaded_plugin(tree_context_loaded);

            let mut coding_cfg = CodingPluginConfig::new(&root_fallback)
                .with_max_read_bytes(config.max_read_bytes)
                .with_lsp_manager(Arc::clone(&lsp_manager));
            if let Some(resolver) = effective_workspace_resolver.as_ref() {
                coding_cfg = coding_cfg.with_resolver(Arc::clone(resolver));
            }
            let coding_tools_loaded = conversation_tools.spread(
                lilia_plugin_coding::tools_plugin(coding_cfg.clone()).build(),
                CodingToolRunner::new(coding_cfg.clone()),
            );
            let coding_ctx_loaded = conversation_tools.spread(
                lilia_plugin_coding::context_plugin(coding_cfg.clone()).build(),
                CodingContextRunner::new(coding_cfg),
            );
            enabled_plugins.push(coding_tools_loaded.manifest.plugin_id.clone());
            enabled_plugins.push(coding_ctx_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(coding_tools_loaded);
            bootstrapper.register_loaded_plugin(coding_ctx_loaded);

            let mut terminal_cfg = TerminalPluginConfig::new(&root_fallback)
                .with_execution_tracker((*terminal_execution_tracker).clone())
                .with_process_manager(agent_processes.clone())
                .with_process_owner_resolver({
                    let product_store = config.product_store.clone();
                    let parent_sessions = config.subagent_parent_sessions.clone();
                    Arc::new(move |session_id| {
                        resolve_conversation_id_for_session(
                            product_store.as_deref(),
                            parent_sessions.as_ref(),
                            session_id,
                        )
                        .map_or_else(|| session_id.to_owned(), |id| id.as_str().to_owned())
                    })
                })
                .with_isolation_resolver({
                    let isolation = Arc::clone(&command_isolation);
                    Arc::new(move |_| isolation.effective())
                });
            if let Some(resolver) = effective_workspace_resolver.as_ref() {
                terminal_cfg = terminal_cfg.with_resolver(Arc::clone(resolver));
            }
            let broadcaster_for_listener = Arc::clone(&terminal_stream_broadcaster);
            let extra_listener = config.terminal_stream_listener.clone();
            let composed_listener: TerminalStreamListener =
                Arc::new(move |session_id, call_id, chunk| {
                    broadcaster_for_listener.publish(LiveTerminalChunk {
                        session_id: session_id.map(str::to_owned),
                        call_id: call_id.map(str::to_owned),
                        stream: chunk.stream,
                        text: chunk.text.clone(),
                        elapsed_ms: chunk.elapsed_ms,
                    });
                    if let Some(listener) = &extra_listener {
                        listener(session_id, call_id, chunk);
                    }
                });
            terminal_cfg = terminal_cfg.with_stream_listener(composed_listener);
            let terminal_loaded = conversation_tools.spread(
                lilia_plugin_terminal::tools_plugin(terminal_cfg.clone()).build(),
                TerminalToolRunner::new(terminal_cfg),
            );
            enabled_plugins.push(terminal_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(terminal_loaded);
        }

        let sync_bundle = bundle.clone();
        // Both keep this callback, so owning them here would keep the engine's stores alive forever.
        let sync_mcp = Arc::downgrade(&mcp);
        let sync_creator = Arc::downgrade(&creator_plugin_runtime);
        let sync_mounted = Arc::clone(&mounted_context_providers);
        let sync_with_memories = profiles_with_memories.clone();
        let sync_home = lilia_home.clone();
        let on_live_reload: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let (Some(sync_mcp), Some(sync_creator)) = (sync_mcp.upgrade(), sync_creator.upgrade())
            else {
                return;
            };
            let mcp_tools: Vec<String> = sync_mcp
                .tool_descriptors()
                .into_iter()
                .map(|descriptor| {
                    let name = descriptor.name.clone();
                    let _ = sync_bundle.tools.register(descriptor);
                    name
                })
                .collect();
            lilia_plugin_creator::sync_tool_registry_allowlist_with_extra(
                &sync_bundle.tools,
                &sync_creator,
                &mcp_tools,
            );
            let mut user_tools: Vec<String> = sync_creator
                .loaded_plugins()
                .into_iter()
                .flat_map(|p| p.tools)
                .collect();
            user_tools.sort();
            user_tools.dedup();

            let data_paths = LiliaDataPaths::from_home(&sync_home);
            let mut specs = crate::profile_store::load_all_profile_specs(&data_paths)
                .unwrap_or_else(|_| {
                    LiliaMode::ALL
                        .into_iter()
                        .map(LiliaProfileSpec::default_for_mode)
                        .collect()
                });
            if let Ok(customs) = crate::profile_store::list_custom_profiles(&data_paths) {
                for custom in customs {
                    specs.push(custom.spec);
                }
            }
            let mounted_snapshot = sync_mounted.read().map(|g| g.clone()).unwrap_or_default();
            let user_providers = sync_creator.active_context_providers();
            for spec in specs {
                if let Ok(compiled) =
                    spec.compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_tools)
                {
                    let mut effective = filter_profile_context_providers(
                        &compiled,
                        &mounted_snapshot,
                        &user_providers,
                    );
                    sync_with_memories.take_from(&mut effective);
                    let _ = sync_bundle.configure_profile(&effective);
                }
            }

            let active_mcp: BTreeSet<String> = mcp_tools.into_iter().collect();
            let active_user: BTreeSet<String> = user_tools.into_iter().collect();
            let ordered: Vec<AgentToolDescriptor> = public_ordered_tools(&sync_bundle.tools)
                .into_iter()
                .filter(|tool| {
                    if tool.name.starts_with("mcp.") {
                        active_mcp.contains(&tool.name)
                    } else if tool.target_protocol_id == USER_PLUGIN_TOOL_PROTOCOL {
                        active_user.contains(&tool.name)
                    } else {
                        true
                    }
                })
                .collect();
            sync_bundle.context.set_tools(ordered);
        });
        mcp.set_tools_changed_callback(Arc::clone(&on_live_reload));

        if let Some(plugins_root) = &config.plugins_root {
            let mounted_snapshot_for_creator = mounted_context_providers
                .read()
                .map(|g| g.iter().cloned().collect())
                .unwrap_or_default();
            let mut creator_cfg = CreatorPluginConfig::new(
                plugins_root,
                config.active_mode.as_str(),
                scope_manager.clone(),
                root_scope.clone(),
                bundle.tools.clone(),
                mounted_snapshot_for_creator,
                PluginRecord::new(&config.writer),
            )
            .with_runtime(Arc::clone(&creator_plugin_runtime))
            .with_on_live_reload(on_live_reload);
            if let Some(mode_resolver) = config.active_mode_resolver.clone() {
                creator_cfg = creator_cfg.with_active_mode_resolver(mode_resolver);
            }
            let creator_tools_loaded =
                lilia_plugin_creator::tools_plugin(creator_cfg.clone()).build();
            let creator_ctx_loaded = lilia_plugin_creator::context_plugin(creator_cfg).build();
            enabled_plugins.push(creator_tools_loaded.manifest.plugin_id.clone());
            enabled_plugins.push(creator_ctx_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(creator_tools_loaded);
            bootstrapper.register_loaded_plugin(creator_ctx_loaded);
        }
        let user_plugins_loaded = lilia_plugin_creator::user_plugins_plugin_with_context_providers(
            Arc::clone(&creator_plugin_runtime),
            &user_context_providers,
        )
        .build();
        let user_plugins_loaded = conversation_tools.spread(
            user_plugins_loaded,
            CreatorPluginRunner::new(Arc::clone(&creator_plugin_runtime)),
        );
        enabled_plugins.push(user_plugins_loaded.manifest.plugin_id.clone());
        bootstrapper.register_loaded_plugin(user_plugins_loaded);

        let browser_tools_loaded = conversation_tools.spread(
            lilia_plugin_browser::tools_plugin(Arc::clone(&browser_sessions)).build(),
            BrowserToolRunner::new(Arc::clone(&browser_sessions)),
        );
        let browser_ctx_loaded =
            lilia_plugin_browser::context_plugin(Arc::clone(&browser_sessions)).build();
        enabled_plugins.push(browser_tools_loaded.manifest.plugin_id.clone());
        enabled_plugins.push(browser_ctx_loaded.manifest.plugin_id.clone());
        bootstrapper.register_loaded_plugin(browser_tools_loaded);
        bootstrapper.register_loaded_plugin(browser_ctx_loaded);

        let web_tools_loaded = conversation_tools.spread(
            lilia_plugin_web::tools_plugin(web_plugin_config.clone()).build(),
            WebToolRunner::new(web_plugin_config),
        );
        enabled_plugins.push(web_tools_loaded.manifest.plugin_id.clone());
        bootstrapper.register_loaded_plugin(web_tools_loaded);

        let mcp_managers: McpManagerLookup = {
            let mcp = Arc::clone(&mcp);
            Arc::new(move |session_id| mcp.of_session(session_id))
        };
        let mcp_tools_loaded = conversation_tools.spread(
            lilia_plugin_mcp::tools_plugin(Arc::clone(&mcp_managers)).build(),
            McpToolRunner::new(mcp_managers),
        );
        enabled_plugins.push(mcp_tools_loaded.manifest.plugin_id.clone());
        bootstrapper.register_loaded_plugin(mcp_tools_loaded);

        let mut skills_cfg =
            SkillsContextConfig::new(Some(lilia_home.clone()), config.workspace_root.clone());
        if let Some(user_home) = config.user_home.as_ref() {
            skills_cfg = skills_cfg.with_user_home(user_home);
        }
        if let Some(resolver) = effective_workspace_resolver.as_ref() {
            skills_cfg = skills_cfg.with_resolver(Arc::clone(resolver));
        }
        let skills_tracker = Arc::clone(&active_session_skills);
        skills_cfg = skills_cfg.with_on_skill_loaded(Arc::new(move |session_id, skill| {
            let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
                return;
            };
            if let Ok(mut guard) = skills_tracker.lock() {
                let entry = guard.entry(sid.to_owned()).or_default();
                if !entry.iter().any(|s| s.eq_ignore_ascii_case(&skill.name)) {
                    entry.push(skill.name.clone());
                }
            }
        }));
        let active_skills_lookup = Arc::clone(&active_session_skills);
        skills_cfg = skills_cfg.with_active_skills_resolver(Arc::new(move |session_id| {
            let trimmed = session_id.trim();
            if trimmed.is_empty() {
                return Vec::new();
            }
            active_skills_lookup
                .lock()
                .ok()
                .and_then(|guard| guard.get(trimmed).cloned())
                .unwrap_or_default()
        }));
        let skills_watcher_res = SkillDirectoryWatcher::watch_roots(
            &extensions.skill_roots(config.workspace_root.as_deref()),
            || {},
        )
        .ok();
        let skills_ctx_loaded =
            lilia_plugin_extensions::skills_context_plugin(skills_cfg.clone()).build();
        let skills_active_ctx_loaded =
            lilia_plugin_extensions::skills_active_context_plugin(skills_cfg.clone()).build();
        let skills_tools_loaded = lilia_plugin_extensions::skills_tools_plugin(skills_cfg).build();
        enabled_plugins.push(skills_ctx_loaded.manifest.plugin_id.clone());
        enabled_plugins.push(skills_active_ctx_loaded.manifest.plugin_id.clone());
        enabled_plugins.push(skills_tools_loaded.manifest.plugin_id.clone());
        bootstrapper.register_loaded_plugin(skills_ctx_loaded);
        bootstrapper.register_loaded_plugin(skills_active_ctx_loaded);
        bootstrapper.register_loaded_plugin(skills_tools_loaded);

        if let (Some(memory_svc), Some(product_store)) = (
            config.memory_service.as_ref(),
            config.product_store.as_ref(),
        ) {
            if config.enable_llm_memory_extraction && !memory_svc.has_structured_extractor() {
                let ext_model = bundle.model.clone();
                let ext_provider_models = Arc::clone(&provider_models);
                let ext_remote_flags = Arc::clone(&provider_remote_flags);
                memory_svc.set_structured_extractor(Some(Arc::new(move |prompt, reply| {
                    extract_memories_via_model_gateway(
                        &ext_model,
                        &ext_provider_models,
                        &ext_remote_flags,
                        prompt,
                        reply,
                    )
                })));
            }
            let memory_tools_loaded =
                memory_tools_plugin(Arc::clone(memory_svc), Arc::clone(product_store)).build();
            enabled_plugins.push(memory_tools_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(memory_tools_loaded);
        }

        if let Some(task_tools) = &task_tools {
            for plugin in [
                lilia_plugin_project::tools_plugin(task_tools.clone()),
                lilia_plugin_project::context_plugin(task_tools.clone()),
            ] {
                let loaded = plugin.build();
                enabled_plugins.push(loaded.manifest.plugin_id.clone());
                bootstrapper.register_loaded_plugin(loaded);
            }
        }

        let subagent_loaded = conversation_tools.by_session().spread(
            subagent_tools_plugin(Arc::clone(&subagent_manager)).build(),
            SubagentToolRunner::new(Arc::clone(&subagent_manager)),
        );
        enabled_plugins.push(subagent_loaded.manifest.plugin_id.clone());
        bootstrapper.register_loaded_plugin(subagent_loaded);

        let todo_loaded = todo_plugin(
            Arc::clone(&todos),
            config.product_store.clone(),
            config.subagent_parent_sessions.clone(),
        )
        .build();
        enabled_plugins.push(todo_loaded.manifest.plugin_id.clone());
        bootstrapper.register_loaded_plugin(todo_loaded);

        let ptc_sessions = bundle.sessions.clone();
        let ptc_tools = bundle.tools.clone();
        let ptc_fallback_profile =
            LiliaProfileSpec::default_for_mode(config.active_mode).profile_id;
        let ptc_allowed_sessions = ptc_sessions.clone();
        let ptc_allowed_tools = ptc_tools.clone();
        let ptc_allowed_fallback_profile = ptc_fallback_profile.clone();
        let ptc_allowed_plan_modes = Arc::clone(&plan_modes);
        let ptc_allowed_product_store = config.product_store.clone();
        let ptc_allowed_subagent_parents = config.subagent_parent_sessions.clone();
        let ptc_plan_modes = Arc::clone(&plan_modes);
        let ptc_permission_modes = Arc::clone(&permission_modes);
        let ptc_product_store = config.product_store.clone();
        let ptc_subagent_parents = config.subagent_parent_sessions.clone();
        let ptc_subagents = Arc::clone(&subagent_manager);
        let ptc_mcp = Arc::downgrade(&mcp);
        let ptc_cancel_generations = Arc::clone(&cancel_generations);
        let mut ptc_cfg = PtcPluginConfig::new()
            .with_stop_resolver(Arc::new(move |session_id| {
                if let Some(flag) = ptc_subagents.cancel_flag(session_id) {
                    return Arc::new(move || flag.load(Ordering::Acquire));
                }
                let generations = Arc::clone(&ptc_cancel_generations);
                let session_id = session_id.to_owned();
                let current = move || {
                    let guard = generations.lock().ok()?;
                    guard.get(&session_id).copied()
                };
                let started = current();
                Arc::new(move || current() != started)
            }))
            .with_hook(Arc::clone(&hook_bridge) as Arc<dyn PtcToolHook>)
            .with_allowed_tools_resolver(Arc::new(move |session_id| {
                let profile_id =
                    resolve_ptc_profile_id(&ptc_sessions, session_id, &ptc_fallback_profile);
                let in_plan_mode = session_id
                    .and_then(|sid| {
                        resolve_conversation_id_for_session(
                            ptc_allowed_product_store.as_deref(),
                            ptc_allowed_subagent_parents.as_ref(),
                            sid,
                        )
                    })
                    .is_some_and(|tid| ptc_allowed_plan_modes.is_enabled(&tid));
                let mut tools = ptc_tools
                    .list(AgentToolListRequest {
                        profile_id: Some(profile_id),
                    })
                    .tools;
                if let Some(mcp) = ptc_mcp.upgrade() {
                    mcp.scope_tools(session_id, &mut tools);
                }
                let allowed = tools
                    .into_iter()
                    .filter(|tool| {
                        !in_plan_mode
                            || !is_mutating_tool_blocked_in_plan_mode(&tool.name, Some(tool))
                    })
                    // A program has no approval of its own for each call.
                    .filter(|tool| !WRITE_TOOLS.contains(&tool.name.as_str()))
                    .map(|tool| tool.name)
                    .collect();
                Some(allowed)
            }))
            .with_session_allowed_tools_resolver(Arc::new(move |session_id| {
                let profile_id = resolve_ptc_profile_id(
                    &ptc_allowed_sessions,
                    session_id,
                    &ptc_allowed_fallback_profile,
                );
                if profile_id.ends_with(PLAN_PROFILE_SUFFIX)
                    || session_id
                        .and_then(|sid| {
                            resolve_conversation_id_for_session(
                                ptc_product_store.as_deref(),
                                ptc_subagent_parents.as_ref(),
                                sid,
                            )
                        })
                        .is_some_and(|tid| ptc_plan_modes.is_enabled(&tid))
                {
                    return None;
                }
                let mut allowed = ptc_permission_modes.tools_always_allowed();
                if let Some(sid) = session_id
                    && let Some(conversation_id) = resolve_conversation_id_for_session(
                        ptc_product_store.as_deref(),
                        ptc_subagent_parents.as_ref(),
                        sid,
                    )
                {
                    allowed.extend(ptc_permission_modes.session_allowed_tools(&conversation_id));
                    match ptc_permission_modes.mode_of_session(Some(&conversation_id), Some(sid)) {
                        Some(LiliaPermissionMode::AutoEdit) => {
                            for tool in ptc_allowed_tools
                                .list(AgentToolListRequest {
                                    profile_id: Some(profile_id),
                                })
                                .tools
                            {
                                if tool.side_effect == ToolSideEffect::WorkspaceWrite {
                                    allowed.insert(tool.name);
                                }
                            }
                        }
                        Some(LiliaPermissionMode::Bypass) => {
                            for tool in ptc_allowed_tools
                                .list(AgentToolListRequest {
                                    profile_id: Some(profile_id),
                                })
                                .tools
                            {
                                allowed.insert(tool.name);
                            }
                        }
                        Some(LiliaPermissionMode::Ask | LiliaPermissionMode::ReadOnly) | None => {}
                    }
                } else if ptc_permission_modes.global_default() == Some(LiliaPermissionMode::Bypass)
                {
                    for tool in ptc_allowed_tools
                        .list(AgentToolListRequest {
                            profile_id: Some(profile_id),
                        })
                        .tools
                    {
                        allowed.insert(tool.name);
                    }
                } else if ptc_permission_modes.global_default()
                    == Some(LiliaPermissionMode::AutoEdit)
                {
                    for tool in ptc_allowed_tools
                        .list(AgentToolListRequest {
                            profile_id: Some(profile_id),
                        })
                        .tools
                    {
                        if tool.side_effect == ToolSideEffect::WorkspaceWrite {
                            allowed.insert(tool.name);
                        }
                    }
                }
                (!allowed.is_empty()).then_some(allowed)
            }));
        if let Some(artifacts_dir) = &config.ptc_artifacts_dir {
            ptc_cfg = ptc_cfg.with_artifacts_dir(artifacts_dir);
        }
        let ptc_loaded =
            lilia_plugin_ptc::tools_plugin(client.clone(), ptc_cfg, bundle.tools.clone()).build();
        enabled_plugins.push(ptc_loaded.manifest.plugin_id.clone());
        bootstrapper.register_loaded_plugin(ptc_loaded);

        let mut bindings = BTreeMap::new();
        let mut surface_bindings = BTreeMap::new();
        if has_context_plugins {
            let (primary_runner_id, primary_plugin_id) = if has_workspace {
                (
                    CONTEXT_PROVIDER_ID,
                    lilia_plugin_workspace::CONTEXT_PLUGIN_ID,
                )
            } else if has_plugins_root {
                (
                    CREATOR_CONTEXT_PROVIDER_ID,
                    lilia_plugin_creator::CONTEXT_PLUGIN_ID,
                )
            } else {
                (
                    BROWSER_CONTEXT_PROVIDER_ID,
                    lilia_plugin_browser::CONTEXT_PLUGIN_ID,
                )
            };
            bindings.insert(
                AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL.to_owned(),
                primary_runner_id.to_owned(),
            );
            surface_bindings.insert(
                format!("protocol:{AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL}"),
                primary_plugin_id.to_owned(),
            );
            surface_bindings.insert(
                format!("task_protocol:{AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL}"),
                primary_plugin_id.to_owned(),
            );
        }

        let runtime_profile = RuntimeProfile {
            profile_id: "lilia.harness.agent.in-process".into(),
            mode: RuntimeProfileMode::LockedBuiltin,
            enabled_plugins: enabled_plugins.clone(),
            bindings,
            surface_bindings,
            supported_extensions: Vec::new(),
            plugin_deployments: enabled_plugins
                .into_iter()
                .map(|plugin_id| (plugin_id, PluginDeploymentKind::Builtin))
                .collect(),
            observability: Default::default(),
            allow_dynamic_registration: false,
            allow_hot_reload: false,
        };

        let async_executor = TokioAsyncExecutor::new(4, 4096, 4096, 64 * 1024 * 1024)
            .map_err(|err| HarnessError::Runtime(err.to_string()))?;

        let runtime = bootstrapper
            .into_host_runtime_with_config(
                runtime_profile,
                HostRuntimeConfig {
                    event_driven: true,
                    async_executor: Some(conversation_tools.executor(async_executor)),
                    task_history_retention: Some(TaskHistoryRetention::new(256, 65536)),
                    ..HostRuntimeConfig::default()
                },
            )
            .map_err(|err| HarnessError::Runtime(err.to_string()))?;

        deferred
            .bind(runtime.host_context())
            .map_err(|err| HarnessError::Runtime(err.to_string()))?;

        let run_states = Arc::<crate::ConversationRunStates>::default();
        run_states.on_settled({
            let mcp = Arc::downgrade(&mcp);
            let run_states = Arc::downgrade(&run_states);
            Arc::new(move |conversation_id| {
                let (Some(mcp), Some(run_states)) = (mcp.upgrade(), run_states.upgrade()) else {
                    return;
                };
                mcp.leave(&McpUser::Conversation(conversation_id.clone()), || {
                    run_states.is_busy(conversation_id)
                });
            })
        });

        Ok(Self {
            runtime,
            bundle,
            persistence,
            missed_at_startup: Mutex::default(),
            recovery_listener: Mutex::default(),
            scope_manager,
            root_scope,
            extensions,
            workspace_root: config.workspace_root,
            workspace_resolver: effective_workspace_resolver,
            plugins_root: config.plugins_root,
            browser_sessions,
            mcp,
            lsp_manager,
            web_search_config,
            terminal_execution_tracker,
            agent_processes,
            command_isolation,
            terminal_stream_broadcaster,
            pty_sessions,
            terminal_service,
            creator_plugin_runtime,
            subagent_manager,
            todos,
            checkpoint_store,
            memory_service: config.memory_service,
            profiles_with_memories,
            workspace_config,
            plan_modes,
            permission_modes,
            product_store: config.product_store.clone(),
            subagent_parent_sessions: config.subagent_parent_sessions.clone(),
            mounted_context_providers,
            profile_prompt_meta,
            profile_models,
            profile_providers,
            profile_max_steps: Mutex::new(BTreeMap::new()),
            profile_permission_modes: Mutex::new(BTreeMap::new()),
            provider_models,
            provider_remote_flags,
            provider_protocols,
            prompt_resolver,
            provider_context_windows,
            provider_model_limits,
            session_context_anchors,
            provider_proxies: Mutex::new(initial_provider_proxies),
            provider_bridges: Mutex::new(initial_provider_bridges),
            retired_bridges: Mutex::new(Vec::new()),
            pending_denials,
            judged_calls,
            taken_answers: TakenAnswers::default(),
            task_tools,
            active_session_skills,
            unsaved_files,
            _skill_watcher: skills_watcher_res,
            conversation_overrides,
            turn_timeout: config.turn_timeout,
            next_task_seq: AtomicU64::new(0),
            session_turn_locks,
            settled_turns,
            conversation_stream_hub,
            adapter_middleware,
            active_tasks: Mutex::new(BTreeMap::new()),
            run_states,
            conversation_stops: ConversationStops::default(),
            conversation_turns: Arc::default(),
            tool_router,
            active_turn_ids,
            cancel_generations,
            cancel_notify,
        })
    }

    pub fn workspace_root(&self) -> Option<&Path> {
        self.workspace_root.as_deref()
    }

    pub fn plugins_root(&self) -> Option<&Path> {
        self.plugins_root.as_deref()
    }

    pub fn browser_sessions(&self) -> Arc<BrowserSessionManager> {
        Arc::clone(&self.browser_sessions)
    }

    pub fn browser_resolve_screenshot_path(
        &self,
        opaque_ref: &str,
    ) -> Result<PathBuf, HarnessError> {
        self.browser_sessions
            .resolve_screenshot_path(opaque_ref)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn shutdown_browser(&self) {
        self.browser_sessions.shutdown();
    }

    pub fn suspend_idle_subsystems_for_minimal(&self) {
        self.browser_sessions.shutdown();
        self.lsp_manager.shutdown_all();
    }

    pub fn migrate_active_session_skills(&self, source_session_id: &str, target_session_id: &str) {
        if source_session_id == target_session_id {
            return;
        }
        if let Ok(mut guard) = self.active_session_skills.lock()
            && let Some(skills) = guard.get(source_session_id).cloned()
            && !skills.is_empty()
        {
            guard.insert(target_session_id.to_owned(), skills);
        }
    }

    pub fn set_session_active_skills(&self, session_id: &str, skills: Vec<String>) {
        let cleaned: Vec<String> = skills
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if let Ok(mut guard) = self.active_session_skills.lock() {
            if cleaned.is_empty() {
                guard.remove(session_id);
            } else {
                guard.insert(session_id.to_owned(), cleaned);
            }
        }
    }

    pub fn session_active_skills(&self, session_id: &str) -> Vec<String> {
        self.active_session_skills
            .lock()
            .ok()
            .and_then(|guard| guard.get(session_id).cloned())
            .unwrap_or_default()
    }

    pub(crate) fn taken_answers(&self) -> &TakenAnswers {
        &self.taken_answers
    }

    pub(crate) fn judged_calls(&self) -> &JudgedCalls {
        &self.judged_calls
    }

    pub(crate) fn task_tools(&self) -> Option<&TaskTools> {
        self.task_tools.as_ref()
    }

    /// The design principles for a turn of the session, at the same place in every turn.
    pub(crate) fn principle_injections(
        &self,
        session: &AgentSession,
    ) -> Vec<AgentMessageContextInjection> {
        let Some(tools) = &self.task_tools else {
            return Vec::new();
        };
        let known = self.tools_for_profile(&session.profile_id);
        let has_tool = |name: &str| known.iter().any(|tool| tool.name == name);
        principles_context(tools, &session.session_id, has_tool)
            .into_iter()
            .map(|principle| AgentMessageContextInjection {
                source_kind: PRINCIPLE_SOURCE.to_owned(),
                text: principle.text,
                source_id: principle.source_id,
                placement: ContextInjectionPlacement::Prefix,
            })
            .collect()
    }

    /// The memories for a message, or those of the turn before if the agent goes on with its work.
    /// None if the profile has none or they cannot be read, which is no reason to stop the turn.
    pub(crate) fn provided_memories(
        &self,
        session: &AgentSession,
        message: &str,
        sent: Option<&SentMessage>,
    ) -> ProvidedMemories {
        let (Some(service), Some(store)) = (&self.memory_service, &self.product_store) else {
            return ProvidedMemories::default();
        };
        if !self.profiles_with_memories.contains(&session.profile_id) {
            return ProvidedMemories::default();
        }
        let Some(sent) = sent.filter(|sent| !sent.goes_on()) else {
            return ProvidedMemories {
                injections: memories_of_last_turn(session, service),
                uncounted: None,
            };
        };
        let (project_id, conversation_id) = scope_of_session(store, &session.session_id);
        let question = MemoryQuestion {
            project_id: project_id.as_ref(),
            conversation_id: conversation_id.as_ref(),
            message,
            first_sent_at: sent.first_sent_at,
        };
        let chosen = service.choose(&question, || self.rules_for(session));
        let chosen = chosen.unwrap_or_default();
        let injections = memory_injections(&chosen);
        let ids = chosen.into_iter().map(|one| one.memory.id);
        let ids: Vec<_> = ids
            .filter(|id| !sent.counted_memories.contains(id))
            .collect();
        ProvidedMemories {
            injections,
            uncounted: (!ids.is_empty()).then(|| UncountedMemories::new(service, ids)),
        }
    }

    /// For each attempt to send a message. What the user switched off since the memories were
    /// chosen stays out.
    pub(crate) fn prepare_memories(
        &self,
        session_id: &str,
        memories: &ProvidedMemories,
        metadata: &mut Option<serde_json::Value>,
    ) {
        if let Some(service) = &self.memory_service {
            drop_inactive(metadata.as_mut(), service);
        }
        let requests = &self.adapter_middleware.memories;
        requests.count_when_sent(session_id, memories.uncounted.clone());
    }

    /// A turn that goes on is given what its message holds, but not the memories that the user
    /// switched off since then.
    fn withhold_inactive_memories(&self, request: &AgentRunRequest) -> Option<WithheldMemories> {
        let service = self.memory_service.as_ref()?;
        let session_id = request.session_id.as_deref()?;
        if !request.messages.is_empty() {
            return None;
        }
        let session = self.get_session(session_id).ok()?;
        let texts = inactive_of_last_turn(&session, service);
        let requests = &self.adapter_middleware.memories;
        (!texts.is_empty()).then(|| requests.withhold(session_id, texts))
    }

    /// The rule files as the model gets them.
    fn rules_for(&self, session: &AgentSession) -> Vec<String> {
        let profile = self.bundle.agent_loop.profile(&session.profile_id);
        let providers = profile.ok().flatten().map(|it| it.context.provider_ids);
        let is_given = |id: &String| id == CONTEXT_PROVIDER_ID;
        let config = self.workspace_config.as_ref();
        let Some(config) = config.filter(|_| providers.iter().flatten().any(is_given)) else {
            return Vec::new();
        };
        let resolver = config.resolver();
        let Ok(sandbox) = resolver.resolve_workspace(Some(&session.session_id)) else {
            return Vec::new();
        };
        let rules = collect_static_rules_context_items(&sandbox, config, "1");
        let rules = rules.unwrap_or_default().into_iter();
        rules.map(|rule| rule.summary).collect()
    }

    pub fn subagent_transcript(
        &self,
        subagent_id: &str,
    ) -> Result<Vec<SubagentTranscriptEntry>, HarnessError> {
        let session_id = child_session_id(subagent_id);
        let session = self.get_session(&session_id)?;
        let is_at_work = self.subagent_manager.is_at_work(subagent_id);
        Ok(transcript(&session, is_at_work))
    }

    pub fn inspect_subagent_worktree_diff(
        &self,
        subagent_id: &str,
    ) -> Result<SubagentWorktreeDiff, HarnessError> {
        self.subagent_manager
            .inspect_subagent_worktree_diff(subagent_id)
    }

    pub fn merge_subagent_worktree(
        &self,
        subagent_id: &str,
        cleanup_after_merge: bool,
    ) -> Result<SubagentWorktreeMergeResult, HarnessError> {
        self.subagent_manager.merge_subagent_worktree(
            subagent_id,
            cleanup_after_merge,
            &self.checkpoint_store,
        )
    }

    pub fn cleanup_subagent_worktree(&self, subagent_id: &str) -> Result<bool, HarnessError> {
        self.subagent_manager.cleanup_subagent_worktree(subagent_id)
    }

    pub fn checkpoint_store(&self) -> Arc<WorkspaceCheckpointStore> {
        Arc::clone(&self.checkpoint_store)
    }

    pub fn resolve_workspace_sandbox(
        &self,
        session_id: Option<&str>,
    ) -> Result<WorkspaceSandbox, HarnessError> {
        if let Some(resolver) = &self.workspace_resolver {
            return resolver
                .resolve_workspace(session_id)
                .map_err(|err| HarnessError::Agent(err.to_string()));
        }
        let root = self.workspace_root.as_deref().ok_or_else(|| {
            HarnessError::Agent("no workspace root is bound for this task or session".into())
        })?;
        WorkspaceSandbox::new(root).map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn list_session_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<Vec<WorkspaceCheckpointSummary>, HarnessError> {
        self.checkpoint_store.list_session_checkpoints(session_id)
    }

    pub fn preview_conversation_checkpoint_restore(
        &self,
        conversation_id: &str,
        session_id: &str,
        turn_id: &str,
        sandbox: &WorkspaceSandbox,
    ) -> Result<CheckpointRestorePreview, HarnessError> {
        self.checkpoint_store.preview_checkpoint_restore(
            sandbox,
            conversation_id,
            session_id,
            turn_id,
        )
    }

    pub fn restore_conversation_checkpoint(
        &self,
        owner: (&str, &str),
        turn_id: &str,
        anyway: &[RestoreAnyway],
        sandbox: &WorkspaceSandbox,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.checkpoint_store.restore_conversation_checkpoint(
            sandbox,
            owner,
            turn_id,
            anyway,
            Some(self.lsp_manager.as_ref()),
        )
    }

    pub fn undo_last_conversation_restore(
        &self,
        conversation_id: &str,
        undo_id: &str,
        sandbox: &WorkspaceSandbox,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.checkpoint_store.undo_last_restore(
            sandbox,
            conversation_id,
            undo_id,
            Some(self.lsp_manager.as_ref()),
        )
    }

    /// Brings the MCP servers `workspace` uses in line with their configuration, and waits for them.
    pub fn reconcile_servers(&self, workspace: &WindowWorkspace) {
        self.mcp.reconcile(&McpPlace::of_window(workspace));
    }

    /// Reads a resource from a server in the directory of the conversation.
    pub(crate) fn read_conversation_mcp_resource(
        &self,
        conversation_id: &lilia_contracts::ConversationId,
        server_name: &str,
        uri: &str,
    ) -> Result<Value, HarnessError> {
        let bindings = match &self.product_store {
            Some(store) => store.list_bindings_for_conversation(conversation_id)?,
            None => Vec::new(),
        };
        let binding = bindings
            .first()
            .ok_or_else(|| McpError::ServerNotConnected(server_name.to_owned()))?;
        Ok(self.mcp.ask(binding.agent_session.as_str(), |servers| {
            servers.read_resource(server_name, uri)
        })?)
    }

    pub(crate) fn mcp(&self) -> &Arc<McpDirectories> {
        &self.mcp
    }

    /// Files with edits the user has not saved. The agent cannot write them until they are gone
    /// from here.
    pub fn set_unsaved_files(&self, files: BTreeSet<PathBuf>) {
        self.unsaved_files.replace(files);
    }

    pub fn lsp_manager(&self) -> Arc<LspManager> {
        Arc::clone(&self.lsp_manager)
    }

    pub fn web_search_config(&self) -> WebSearchConfig {
        self.web_search_config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    pub fn update_web_search_config(&self, config: WebSearchConfig) {
        match self.web_search_config.write() {
            Ok(mut guard) => *guard = config,
            Err(poisoned) => *poisoned.into_inner() = config,
        }
    }

    /// The conversation a session, or the subagent session of one, works on.
    pub fn conversation_id_for_session(
        &self,
        session_id: &str,
    ) -> Option<lilia_contracts::ConversationId> {
        resolve_conversation_id_for_session(
            self.product_store.as_deref(),
            self.subagent_parent_sessions.as_ref(),
            session_id,
        )
    }

    pub(crate) fn product_store(&self) -> Option<&SqliteProductStore> {
        self.product_store.as_deref()
    }

    /// Long-running processes the agent started, owned by conversation id.
    pub fn agent_processes(&self) -> &AgentProcessManager {
        &self.agent_processes
    }

    pub fn command_isolation(&self) -> CommandIsolationPrefs {
        self.command_isolation.prefs()
    }

    pub fn set_command_isolation(&self, prefs: CommandIsolationPrefs) -> Result<(), HarnessError> {
        self.command_isolation.set(prefs)
    }

    pub fn terminal_execution_tracker(&self) -> Arc<TerminalExecutionTracker> {
        Arc::clone(&self.terminal_execution_tracker)
    }

    pub fn subscribe_terminal_stream(&self) -> TerminalStreamSubscription {
        self.terminal_stream_broadcaster.subscribe()
    }

    pub fn pty_sessions(&self) -> Arc<PtySessionManager> {
        Arc::clone(&self.pty_sessions)
    }

    pub fn terminal_service(&self) -> Arc<LiliaPtyTerminalService> {
        Arc::clone(&self.terminal_service)
    }

    pub fn creator_plugin_runtime(&self) -> Arc<CreatorPluginRuntime> {
        Arc::clone(&self.creator_plugin_runtime)
    }

    pub fn loaded_user_plugin_tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .creator_plugin_runtime
            .loaded_plugins()
            .into_iter()
            .flat_map(|plugin| plugin.tools)
            .collect();
        names.sort();
        names.dedup();
        names
    }

    pub(crate) fn conversation_stops(&self) -> &ConversationStops {
        &self.conversation_stops
    }

    pub(crate) fn conversation_turns(&self) -> &Arc<ConversationTurns> {
        &self.conversation_turns
    }

    pub fn run_states(&self) -> &Arc<crate::ConversationRunStates> {
        &self.run_states
    }

    pub fn todos(&self) -> &TodoStore {
        &self.todos
    }

    pub fn subagent_manager(&self) -> Arc<SubagentManager> {
        Arc::clone(&self.subagent_manager)
    }

    pub fn memory_service(&self) -> Option<Arc<MemoryService>> {
        self.memory_service.clone()
    }

    pub fn sync_context_tools(&self) {
        let active_mcp: BTreeSet<String> = self
            .mcp
            .tool_descriptors()
            .into_iter()
            .map(|d| d.name)
            .collect();
        let active_user: BTreeSet<String> =
            self.loaded_user_plugin_tool_names().into_iter().collect();
        let ordered: Vec<AgentToolDescriptor> = public_ordered_tools(&self.bundle.tools)
            .into_iter()
            .filter(|tool| {
                if tool.name.starts_with("mcp.") {
                    active_mcp.contains(&tool.name)
                } else if tool.target_protocol_id == USER_PLUGIN_TOOL_PROTOCOL {
                    active_user.contains(&tool.name)
                } else {
                    true
                }
            })
            .collect();
        if !ordered.is_empty() {
            self.bundle.context.set_tools(ordered);
        }
    }

    /// Registers the tools of all connected MCP servers, whatever their directory, into `ToolRegistry`
    /// and returns their canonical names (`mcp.<server>.<tool>`).
    pub fn register_mcp_tool_descriptors(&self) -> Result<Vec<String>, HarnessError> {
        let descriptors = self.mcp.tool_descriptors();
        let mut names = Vec::with_capacity(descriptors.len());
        for descriptor in descriptors {
            names.push(descriptor.name.clone());
            self.bundle
                .tools
                .register(descriptor)
                .map_err(|err| HarnessError::Agent(err.message))?;
        }
        lilia_plugin_creator::sync_tool_registry_allowlist_with_extra(
            &self.bundle.tools,
            &self.creator_plugin_runtime,
            &names,
        );
        self.sync_context_tools();
        names.sort();
        names.dedup();
        Ok(names)
    }

    pub(crate) fn hook_prompt_evaluator(&self) -> Option<&HookPromptEvaluator> {
        self.extensions.prompt_evaluator.as_ref()
    }

    pub fn discover_skills(
        &self,
        workspace_root: Option<&Path>,
    ) -> Result<SkillDiscoveryReport, HarnessError> {
        let resolved = workspace_root
            .map(Path::to_path_buf)
            .or_else(|| self.resolve_effective_workspace(None));
        Ok(self.extensions.discover_skills(resolved.as_deref())?)
    }

    /// The hooks a session runs, which are read again every time.
    pub(crate) fn hook_engine(&self, session_id: &str) -> Result<HookEngine, HarnessError> {
        let workspace = self
            .resolve_effective_workspace(Some(session_id))
            .or_else(|| self.resolve_effective_workspace(None));
        Ok(self.extensions.hook_engine(workspace, Some(session_id))?)
    }

    pub(crate) fn hook_effects(&self) -> &HookEffects {
        &self.extensions.hook_effects
    }

    pub(crate) fn resolve_effective_workspace(&self, session_id: Option<&str>) -> Option<PathBuf> {
        if let Some(resolver) = &self.workspace_resolver {
            let sandbox = resolver.resolve_workspace(session_id).ok()?;
            return Some(sandbox.root().to_path_buf());
        }
        self.workspace_root.clone()
    }

    pub fn plan_modes(&self) -> &Arc<PlanModeRegistry> {
        &self.plan_modes
    }

    pub fn permission_modes(&self) -> &Arc<PermissionModeRegistry> {
        &self.permission_modes
    }

    pub fn effective_lilia_permission_mode(
        &self,
        conversation_id: Option<&lilia_contracts::ConversationId>,
        profile_id: Option<&str>,
        fallback: LiliaPermissionMode,
    ) -> LiliaPermissionMode {
        let chosen = match conversation_id {
            Some(conversation) => self.permission_modes.lilia_mode_for(conversation),
            None => self.permission_modes.global_default(),
        };
        chosen.unwrap_or_else(|| self.unchosen_lilia_permission_mode(profile_id, fallback))
    }

    /// The mode of a conversation as long as none was chosen for it or globally.
    pub(crate) fn unchosen_lilia_permission_mode(
        &self,
        profile_id: Option<&str>,
        fallback: LiliaPermissionMode,
    ) -> LiliaPermissionMode {
        profile_id
            .and_then(|pid| self.effective_lilia_permission_for_profile(pid))
            .unwrap_or(fallback)
    }

    pub fn conversation_overrides(&self) -> &Arc<ConversationModelSettingsRegistry> {
        &self.conversation_overrides
    }

    pub fn resolve_model_limits_for_provider(
        &self,
        provider_id: Option<&str>,
        model_id: Option<&str>,
    ) -> ResolvedModelLimits {
        let resolved_provider = provider_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| self.default_provider_id());
        let resolved_model = model_id
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                resolved_provider.as_ref().and_then(|pid| {
                    self.provider_models
                        .lock()
                        .ok()
                        .and_then(|guard| guard.get(pid).cloned())
                })
            })
            .or_else(|| self.active_default_model());
        let (limits, _) = resolve_limits_and_protocol_from_maps(
            &self.provider_protocols,
            &self.provider_context_windows,
            &self.provider_model_limits,
            resolved_provider.as_deref(),
            resolved_model.as_deref(),
        );
        limits
    }

    pub fn effective_context_window_for_provider(
        &self,
        provider_id: Option<&str>,
        model_id: Option<&str>,
    ) -> u64 {
        self.resolve_model_limits_for_provider(provider_id, model_id)
            .context_window
    }

    pub fn context_budget_plan_for_provider(
        &self,
        provider_id: Option<&str>,
        model_id: Option<&str>,
    ) -> ContextBudgetPlan {
        let limits = self.resolve_model_limits_for_provider(provider_id, model_id);
        ContextBudgetPlan::for_limits(limits.context_window, limits.max_output_tokens)
    }

    pub fn session_context_anchor(&self, session_id: &str) -> Option<StepContextAnchor> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.session_context_anchors
            .lock()
            .ok()
            .and_then(|guard| guard.get(trimmed).copied())
    }

    pub fn record_session_context_anchor(&self, session_id: &str, anchor: StepContextAnchor) {
        let trimmed = session_id.trim();
        if trimmed.is_empty() || anchor.input_tokens == 0 {
            return;
        }
        if let Ok(mut guard) = self.session_context_anchors.lock() {
            guard.insert(trimmed.to_owned(), anchor);
        }
    }

    pub fn clear_session_context_anchor(&self, session_id: &str) {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.session_context_anchors.lock() {
            guard.remove(trimmed);
        }
    }

    fn model_limits_for(&self, provider_id: &str, model_id: &str) -> Option<LiliaModelLimits> {
        lookup_provider_model_limits(&self.provider_model_limits, provider_id, model_id)
    }

    pub fn model_max_output_tokens(
        &self,
        provider_id: Option<&str>,
        model_id: Option<&str>,
    ) -> Option<u64> {
        self.model_limits_for(provider_id?, model_id?)
            .and_then(|limits| limits.max_output_tokens)
    }

    pub fn provider_proxy_url(&self, provider_id: &str) -> Option<String> {
        self.provider_proxies
            .lock()
            .ok()
            .and_then(|guard| guard.get(provider_id.trim()).cloned())
    }

    pub(crate) fn session_cancel_generation(&self, session_id: &str) -> u64 {
        self.cancel_generations
            .lock()
            .ok()
            .and_then(|guard| guard.get(session_id).copied())
            .unwrap_or(0)
    }

    pub fn scope_manager(&self) -> &PluginScopeManager {
        &self.scope_manager
    }

    pub fn root_scope(&self) -> &ScopeId {
        &self.root_scope
    }

    pub fn tool_registry(&self) -> &ToolRegistry {
        &self.bundle.tools
    }

    pub fn mounted_context_providers(&self) -> Vec<String> {
        let mut combined: BTreeSet<String> = self
            .mounted_context_providers
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        for cp in self.creator_plugin_runtime.active_context_providers() {
            combined.insert(cp);
        }
        combined.into_iter().collect()
    }

    pub fn persistence(&self) -> &SqliteSessionPersistence {
        &self.persistence
    }

    pub fn session_store(&self) -> &SessionStore {
        &self.bundle.sessions
    }

    pub(crate) fn is_provider_registered(&self, provider_id: &str) -> bool {
        let registered = self.bundle.model.list_provider_ids();
        registered.iter().any(|id| id == provider_id.trim())
    }

    pub(crate) fn lilia_home(&self) -> &Path {
        &self.extensions.lilia_home
    }

    pub(crate) fn is_profile_configured(&self, profile_id: &str) -> bool {
        self.profile_models
            .lock()
            .is_ok_and(|models| models.contains_key(profile_id))
    }

    pub fn has_registered_provider(&self) -> bool {
        !self.bundle.model.health_snapshot().providers.is_empty()
    }

    pub fn tools_for_profile(
        &self,
        profile_id: &str,
    ) -> Vec<mutsuki_agent_contracts::AgentToolDescriptor> {
        self.bundle
            .tools
            .list(AgentToolListRequest {
                profile_id: Some(profile_id.to_owned()),
            })
            .tools
    }

    pub fn set_profile_spec_settings(&self, spec: &LiliaProfileSpec) {
        let custom_instructions = filter_user_custom_instructions(&spec.system_instructions);
        if let Ok(mut guard) = self.profile_prompt_meta.write() {
            guard.insert(spec.profile_id.clone(), (spec.mode, custom_instructions));
        }
        if let Ok(mut guard) = self.profile_max_steps.lock() {
            match spec.max_steps.filter(|&n| n > 0) {
                Some(steps) => {
                    guard.insert(spec.profile_id.clone(), steps);
                }
                None => {
                    guard.remove(&spec.profile_id);
                }
            }
        }
        if let Ok(mut guard) = self.profile_permission_modes.lock() {
            match spec.default_permission_mode {
                Some(mode) => {
                    guard.insert(spec.profile_id.clone(), mode);
                }
                None => {
                    guard.remove(&spec.profile_id);
                }
            }
        }
    }

    pub fn effective_max_steps_for_profile(&self, profile_id: &str) -> Option<u32> {
        self.profile_max_steps
            .lock()
            .ok()
            .and_then(|guard| guard.get(profile_id).copied())
    }

    pub fn effective_lilia_permission_for_profile(
        &self,
        profile_id: &str,
    ) -> Option<LiliaPermissionMode> {
        self.profile_permission_modes
            .lock()
            .ok()
            .and_then(|guard| guard.get(profile_id).copied())
    }

    pub fn configure_profile(&self, profile: &AgentRuntimeProfile) -> Result<(), HarnessError> {
        let mounted = self
            .mounted_context_providers
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        let user_providers = self.creator_plugin_runtime.active_context_providers();
        let mut effective = filter_profile_context_providers(profile, &mounted, &user_providers);
        self.profiles_with_memories.take_from(&mut effective);
        self.bundle
            .configure_profile(&effective)
            .map_err(|err| HarnessError::Profile(err.message))?;
        if let Ok(mut guard) = self.profile_models.lock() {
            if let Some(trimmed) = effective
                .adapters
                .first()
                .map(|a| a.model.trim().to_owned())
                .filter(|m| !m.is_empty())
            {
                guard.insert(effective.profile_id.clone(), trimmed);
            } else {
                guard.remove(&effective.profile_id);
            }
        }
        if let Ok(mut guard) = self.profile_providers.lock() {
            if let Some(trimmed) = effective
                .adapters
                .first()
                .map(|a| a.provider_instance_id.trim().to_owned())
                .filter(|p| !p.is_empty())
            {
                guard.insert(effective.profile_id.clone(), trimmed);
            } else {
                guard.remove(&effective.profile_id);
            }
        }
        Ok(())
    }

    pub fn resolve_effective_provider_and_model(
        &self,
        profile_id: &str,
        conversation_id: Option<&lilia_contracts::ConversationId>,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        self.prompt_resolver.resolve_effective_provider_and_model(
            profile_id,
            conversation_id,
            provider_override,
            model_override,
        )
    }

    pub fn resolve_prompt_target(
        &self,
        profile_id: &str,
        conversation_id: Option<&lilia_contracts::ConversationId>,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> ResolvedPromptTarget {
        self.prompt_resolver.resolve_prompt_target(
            profile_id,
            conversation_id,
            provider_override,
            model_override,
        )
    }

    pub fn profile_system_injections(&self, profile_id: &str) -> Vec<AgentMessageContextInjection> {
        let target = self
            .prompt_resolver
            .resolve_prompt_target(profile_id, None, None, None);
        self.prompt_resolver.system_injections_for_target(&target)
    }

    /// Resolves static `Prefix` system injections adapted to the active `(model_id, protocol_family)`
    /// for `profile_id`, preserving deterministic prefix cache ordering.
    pub fn profile_system_injections_for_model(
        &self,
        profile_id: &str,
        model_id: Option<&str>,
        protocol_family: Option<&str>,
    ) -> Vec<AgentMessageContextInjection> {
        let mut target = self
            .prompt_resolver
            .resolve_prompt_target(profile_id, None, None, model_id);
        if let Some(proto) = protocol_family.map(str::trim).filter(|p| !p.is_empty()) {
            target.protocol_family = proto.to_owned();
        }
        self.prompt_resolver.system_injections_for_target(&target)
    }

    fn can_read_principles(&self, profile_id: &str) -> bool {
        let tools = self.tools_for_profile(profile_id);
        tools.iter().any(|tool| tool.name == PRINCIPLE_GET)
    }

    fn session_target_prefix_injections(
        &self,
        source_session_id: &str,
        target_profile_id: &str,
    ) -> Vec<AgentMessageContextInjection> {
        let conversation_id = resolve_conversation_id_for_session(
            self.product_store.as_deref(),
            self.subagent_parent_sessions.as_ref(),
            source_session_id,
        );
        let target = self.prompt_resolver.resolve_prompt_target(
            target_profile_id,
            conversation_id.as_ref(),
            None,
            None,
        );
        self.prompt_resolver.system_injections_for_target(&target)
    }

    pub fn inspect_prompt_assembly(
        &self,
        mode: LiliaMode,
        profile_id: &str,
        user_custom: &[String],
        model_id: &str,
        protocol_family: &str,
        plan_mode: bool,
    ) -> PromptAssemblyInspection {
        let tools = self.tools_for_profile(profile_id);
        let mut tool_ids: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
        tool_ids.sort();
        tool_ids.dedup();
        let tool_tokens = crate::compact::estimate_prompt_overhead_tokens(&[], &tools);
        build_prompt_assembly_inspection(PromptAssemblyInspectionInput {
            mode,
            profile_id,
            model_id,
            protocol_family,
            user_custom_instructions: user_custom,
            include_windows_note: cfg!(target_os = "windows"),
            sorted_tool_ids: &tool_ids,
            estimated_tool_tokens: tool_tokens,
            plan_mode_active: plan_mode,
        })
    }

    pub fn register_adapter_provider(
        &self,
        descriptor: ProviderInstanceDescriptor,
        adapter: Arc<dyn ModelProtocolAdapter>,
    ) -> Result<(), HarnessError> {
        self.upsert_provider(LiliaProviderConfig::Adapter {
            descriptor,
            adapter,
            set_as_default: false,
        })
    }

    pub fn upsert_provider(&self, cfg: LiliaProviderConfig) -> Result<(), HarnessError> {
        let (provider_id, model_opt, set_as_default) = provider_meta(&cfg);
        let protocol_hint = provider_protocol_hint(&cfg);
        let (_, _, proxy_opt, _, cw_opt, limits) = unwrap_provider_options(&cfg);
        let tools = public_ordered_tools(&self.bundle.tools);
        let (provider, bridge_opt) = build_model_provider(&cfg, &tools, &self.adapter_middleware)?;
        self.bundle.model.register(provider);
        if let Ok(mut guard) = self.provider_protocols.lock() {
            guard.insert(provider_id.clone(), protocol_hint);
        }
        let old_bridge = if let Ok(mut guard) = self.provider_bridges.lock() {
            if let Some(bridge) = bridge_opt {
                guard.insert(provider_id.clone(), bridge)
            } else {
                guard.remove(&provider_id)
            }
        } else {
            None
        };
        if let Some(old) = old_bridge {
            old.retire();
            if let Ok(mut retired) = self.retired_bridges.lock() {
                retired.retain(|b| Arc::strong_count(b) > 1);
                retired.push(old);
            }
        }
        if let Ok(mut guard) = self.provider_models.lock() {
            if let Some(model) = model_opt {
                guard.insert(provider_id.clone(), model);
            } else {
                guard.remove(&provider_id);
            }
        }
        if let Ok(mut guard) = self.provider_remote_flags.lock() {
            guard.insert(provider_id.clone(), provider_is_real_remote(&cfg));
        }
        if let Ok(mut guard) = self.provider_context_windows.lock() {
            if let Some(cw) = cw_opt.filter(|v| *v > 0) {
                guard.insert(provider_id.clone(), cw);
            } else {
                guard.remove(&provider_id);
            }
        }
        if let Ok(mut guard) = self.provider_model_limits.lock() {
            if limits.is_empty() {
                guard.remove(&provider_id);
            } else {
                guard.insert(provider_id.clone(), limits);
            }
        }
        if let Ok(mut guard) = self.provider_proxies.lock() {
            if let Some(proxy) = proxy_opt {
                guard.insert(provider_id.clone(), proxy);
            } else {
                guard.remove(&provider_id);
            }
        }
        let current_default = self.bundle.model.default_provider();
        let active_ids = self.bundle.model.list_provider_ids();
        let default_is_valid = !current_default.is_empty()
            && active_ids
                .iter()
                .any(|existing| existing == &current_default);
        if set_as_default || !default_is_valid {
            self.bundle.model.set_default_provider(provider_id);
        }
        Ok(())
    }

    /// Sets the provider that takes over when `provider_id` is unavailable.
    pub fn set_provider_fallback(&self, provider_id: &str, fallback: Option<&str>) {
        self.adapter_middleware
            .set_fallback(provider_id.trim(), fallback);
    }

    pub fn conversation_cost_limit_usd(&self, conversation_id: &str) -> Option<f64> {
        self.conversation_overrides.cost_limit_usd(conversation_id)
    }

    pub fn set_conversation_cost_limit_usd(
        &self,
        conversation_id: &str,
        limit: Option<f64>,
    ) -> Result<(), HarnessError> {
        self.conversation_overrides
            .set_cost_limit_usd(conversation_id, limit)
    }

    pub(crate) fn limit_run_cost(
        &self,
        conversation_id: &str,
        limit: crate::model_middleware::RunCostLimit,
    ) -> crate::model_middleware::RunLimitGuard {
        self.adapter_middleware
            .cost_ledger
            .limit_run(conversation_id, limit)
    }

    pub(crate) fn on_spent(&self, listener: crate::model_middleware::SpendListener) {
        self.adapter_middleware.cost_ledger.set_listener(listener);
    }

    /// What the conversation cost until now, also in the turn at work. `None` if no turn was
    /// started since the program was.
    pub(crate) fn conversation_cost_usd(&self, conversation_id: &str) -> Option<f64> {
        self.adapter_middleware.cost_ledger.spent(conversation_id)
    }

    pub(crate) fn seed_conversation_cost(
        &self,
        conversation_id: &str,
        total_usd: impl FnOnce() -> Option<f64>,
    ) {
        self.adapter_middleware
            .cost_ledger
            .seed(conversation_id, total_usd);
    }

    pub fn remove_provider(&self, provider_id: &str) -> Result<bool, HarnessError> {
        let target = provider_id.trim();
        let removed = self.bundle.model.unregister(target);
        self.adapter_middleware.remove_provider(target);
        if let Ok(mut guard) = self.provider_models.lock() {
            guard.remove(target);
        }
        if let Ok(mut guard) = self.provider_remote_flags.lock() {
            guard.remove(target);
        }
        if let Ok(mut guard) = self.provider_protocols.lock() {
            guard.remove(target);
        }
        if let Ok(mut guard) = self.provider_context_windows.lock() {
            guard.remove(target);
        }
        if let Ok(mut guard) = self.provider_model_limits.lock() {
            guard.remove(target);
        }
        if let Ok(mut guard) = self.provider_proxies.lock() {
            guard.remove(target);
        }
        let old_bridge = self
            .provider_bridges
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(target));
        drop(old_bridge);
        let current_default = self.bundle.model.default_provider();
        let remaining = self.bundle.model.list_provider_ids();
        if current_default == target
            || current_default.is_empty()
            || !remaining
                .iter()
                .any(|existing| existing == &current_default)
        {
            if let Some(next_id) = remaining.into_iter().next() {
                self.bundle.model.set_default_provider(next_id);
            } else {
                self.bundle.model.set_default_provider(String::new());
            }
        }
        Ok(removed)
    }

    pub fn set_default_provider(&self, provider_id: &str) -> Result<(), HarnessError> {
        self.set_default_provider_and_model(provider_id, None)
    }

    pub fn set_default_provider_and_model(
        &self,
        provider_id: &str,
        model: Option<&str>,
    ) -> Result<(), HarnessError> {
        let target = provider_id.trim();
        let registered = self.bundle.model.list_provider_ids();
        if !registered.iter().any(|id| id == target) {
            return Err(HarnessError::Agent(format!(
                "provider `{target}` is not registered"
            )));
        }
        self.bundle.model.set_default_provider(target.to_owned());
        if let Some(cleaned_model) = model.map(str::trim).filter(|m| !m.is_empty())
            && let Ok(mut guard) = self.provider_models.lock()
        {
            guard.insert(target.to_owned(), cleaned_model.to_owned());
        }
        Ok(())
    }

    pub fn default_provider_id(&self) -> Option<String> {
        self.prompt_resolver.default_provider_id()
    }

    pub fn active_default_model(&self) -> Option<String> {
        self.prompt_resolver.active_default_model()
    }

    pub fn effective_provider_for_profile(&self, profile_id: &str) -> Option<String> {
        self.prompt_resolver
            .effective_provider_for_profile(profile_id)
    }

    pub fn effective_protocol_for_profile(&self, profile_id: &str) -> Option<String> {
        self.prompt_resolver
            .effective_protocol_for_profile(profile_id)
    }

    pub fn protocol_for_provider(&self, provider_id: &str) -> Option<String> {
        self.prompt_resolver.protocol_for_provider(provider_id)
    }

    pub fn effective_model_for_profile(&self, profile_id: &str) -> Option<String> {
        self.prompt_resolver.effective_model_for_profile(profile_id)
    }

    pub fn subscribe_session_stream(
        &self,
        session_id: &str,
    ) -> Result<SessionStreamHandle, HarnessError> {
        let session = self.get_session(session_id)?;
        let after_seq = session.events.last().map_or(0, |env| env.sequence);
        let durable = self
            .bundle
            .sessions
            .subscribe_events(session_id, after_seq)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let live = self.bundle.model.subscribe_live(session_id);
        Ok(SessionStreamHandle { durable, live })
    }

    pub fn record_conversation_session_binding(
        &self,
        conversation_id: &lilia_contracts::ConversationId,
        session_id: &str,
        baseline_after_seq: u64,
    ) {
        self.conversation_stream_hub.record_binding(
            conversation_id.as_str(),
            session_id,
            baseline_after_seq,
        );
    }

    pub fn push_conversation_status_note(
        &self,
        conversation_id: &lilia_contracts::ConversationId,
        note: impl Into<String>,
    ) {
        self.conversation_stream_hub
            .push_status_note(conversation_id.as_str(), note);
    }

    pub fn subscribe_conversation_stream(
        &self,
        conversation_id: &lilia_contracts::ConversationId,
        initial_session_id: &str,
    ) -> Result<ConversationStreamHandle, HarnessError> {
        let session = self.get_session(initial_session_id)?;
        let after_seq = session.events.last().map_or(0, |env| env.sequence);
        let durable_sub = self
            .bundle
            .sessions
            .subscribe_events(initial_session_id, after_seq)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let live_sub = self.bundle.model.subscribe_live(initial_session_id);
        let tracker = self.conversation_stream_hub.tracker_for_conversation(
            conversation_id.as_str(),
            initial_session_id,
            after_seq,
        );
        let (active_gen, _, _) = tracker.current_snapshot();
        Ok(ConversationStreamHandle {
            durable: ConversationDurableStream {
                bundle: self.bundle.clone(),
                tracker: Arc::clone(&tracker),
                active_gen,
                active_session_id: initial_session_id.to_owned(),
                sub: durable_sub,
            },
            live: ConversationLiveStream {
                bundle: self.bundle.clone(),
                tracker: Arc::clone(&tracker),
                inner: Mutex::new((active_gen, initial_session_id.to_owned(), live_sub)),
            },
            tracker,
        })
    }

    pub fn create_session(
        &self,
        profile_id: impl Into<String>,
        title: Option<String>,
    ) -> Result<AgentSession, HarnessError> {
        self.bundle
            .sessions
            .create(AgentSessionCreateRequest {
                session_id: None,
                profile_id: profile_id.into(),
                title,
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn append_session_history(
        &self,
        session_id: &str,
        messages: Vec<AgentMessage>,
        events: Vec<AgentEventEnvelope>,
        advance_turn: bool,
    ) -> Result<AgentSession, HarnessError> {
        self.bundle
            .sessions
            .append(AgentSessionAppendRequest {
                session_id: session_id.to_owned(),
                messages,
                events,
                advance_turn,
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn get_session(&self, session_id: &str) -> Result<AgentSession, HarnessError> {
        self.find_session(session_id)?
            .ok_or_else(|| HarnessError::Agent(format!("session `{session_id}` not found")))
    }

    /// `None` if there is no such session, which is not the same as one that cannot be read.
    pub(crate) fn find_session(
        &self,
        session_id: &str,
    ) -> Result<Option<AgentSession>, HarnessError> {
        let request = AgentSessionGetRequest {
            session_id: session_id.to_owned(),
        };
        match self.bundle.sessions.get(request) {
            Ok(session) => Ok(Some(session)),
            Err(error) if error.code == "agent.not_found" => Ok(None),
            Err(error) => Err(crate::session_store::history_error(error)),
        }
    }

    fn acquire_session_turn_lock(&self, session_id: Option<&str>) -> Option<Arc<Mutex<()>>> {
        turn_lock_of(&self.session_turn_locks, session_id?)
    }

    pub fn run_turn(&self, request: AgentRunRequest) -> Result<AgentRunResult, HarnessError> {
        self.run_turn_unless(request, &|| false)
    }

    /// `is_stopped` tells about a stop that came before there was a task to cancel.
    pub(crate) fn run_turn_unless(
        &self,
        mut request: AgentRunRequest,
        is_stopped: &dyn Fn() -> bool,
    ) -> Result<AgentRunResult, HarnessError> {
        let _session_lock_arc = self.acquire_session_turn_lock(request.session_id.as_deref());
        let _session_guard = _session_lock_arc
            .as_ref()
            .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(limit) = self.effective_max_steps_for_profile(&request.profile_id) {
            request.max_steps = limit;
        }
        if request
            .turn_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
        {
            request.turn_id = Some(format!("turn-{}", uuid::Uuid::new_v4()));
        }
        let started_at = Instant::now();
        let running = request
            .session_id
            .as_deref()
            .map(|sid| self.subagent_manager.turn_runs(sid));
        let withheld = self.withhold_inactive_memories(&request);
        let result = self.run_locked_turn(&request, is_stopped);
        drop(withheld);
        drop(running);
        if let (Some(session_id), Some(turn_id)) = (&request.session_id, &request.turn_id) {
            self.forget_settled_turns_before(session_id, turn_id);
        }
        self.settle_turn_summary(&request, started_at.elapsed(), &result);
        result
    }

    fn run_locked_turn(
        &self,
        request: &AgentRunRequest,
        is_stopped: &dyn Fn() -> bool,
    ) -> Result<AgentRunResult, HarnessError> {
        let turn_id_for_cancel = request.turn_id.clone().unwrap_or_default();
        let session_id_for_cancel = request.session_id.clone();
        if let Some(session_id) = &session_id_for_cancel {
            // An answer can continue a turn that was ended.
            if let Some(turns) = lock_settled(&self.settled_turns).get_mut(session_id) {
                turns.remove(&turn_id_for_cancel);
            }
        }
        let live_sub = session_id_for_cancel
            .as_deref()
            .map(|sid| self.bundle.model.subscribe_live(sid));
        let term_sub = self.terminal_stream_broadcaster.subscribe();
        let seq = self.next_task_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let session_label = request
            .session_id
            .as_deref()
            .unwrap_or("ephemeral")
            .to_owned();
        let task_id = format!("lilia-turn:{session_label}:{seq}");
        let payload = serde_json::to_value(request)?;
        if let Some(sid) = session_id_for_cancel.as_deref()
            && let Ok(mut guard) = self.active_turn_ids.lock()
        {
            guard.insert(sid.to_owned(), turn_id_for_cancel.clone());
        }
        let handle = match self
            .runtime
            .submit_task(Task::new(task_id, AGENT_RUN_PROTOCOL, payload))
        {
            Ok(handle) => handle,
            Err(err) => {
                if let Some(sid) = session_id_for_cancel.as_deref()
                    && let Ok(mut guard) = self.active_turn_ids.lock()
                {
                    guard.remove(sid);
                }
                return Err(HarnessError::Runtime(err.to_string()));
            }
        };

        if let Ok(mut guard) = self.active_tasks.lock() {
            guard
                .entry(session_label.clone())
                .or_default()
                .push(handle.clone());
        }
        // From now on a stop finds the task.
        if is_stopped() {
            let _ = self.runtime.cancel_task(&handle);
        }

        let hard_ceiling = self.turn_timeout;
        let idle_limit = self
            .turn_timeout
            .min(Duration::from_secs(DEFAULT_IDLE_TURN_TIMEOUT_SECS));
        let mut started_at = Instant::now();
        let mut last_activity = started_at;
        let mut last_event_seq = session_id_for_cancel
            .as_deref()
            .and_then(|sid| self.get_session(sid).ok())
            .map_or(0, |s| s.next_event_sequence);
        let mut accumulated_live_text = String::new();
        let mut waited_outcome: Option<TaskOutcome> = None;
        let mut wait_error: Option<HarnessError> = None;

        let mut subagent_sub = self.subagent_manager.subscribe_live();
        loop {
            let slice_started = Instant::now();
            let elapsed_total = started_at.elapsed();
            let elapsed_idle = last_activity.elapsed();
            if elapsed_total >= hard_ceiling || elapsed_idle >= idle_limit {
                break;
            }
            let remaining = hard_ceiling
                .saturating_sub(elapsed_total)
                .min(idle_limit.saturating_sub(elapsed_idle));
            let slice = remaining
                .min(TURN_WAIT_SLICE)
                .max(Duration::from_millis(10));

            match self.runtime.wait_task_states(vec![handle.clone()], slice) {
                Ok(states) => {
                    if let Some(outcome) = states.into_iter().find_map(|state| state.outcome) {
                        waited_outcome = Some(outcome);
                        break;
                    }
                }
                Err(err) => {
                    wait_error = Some(HarnessError::Runtime(err.to_string()));
                    break;
                }
            }

            let mut progressed = false;
            if let Some(sub) = live_sub.as_ref() {
                while let Some(ev) = sub.try_recv() {
                    progressed = true;
                    if ev
                        .turn_id
                        .as_deref()
                        .is_none_or(|t| t == turn_id_for_cancel)
                        && let ModelStreamEvent::MessageDelta { text, .. } = ev.event
                    {
                        accumulated_live_text.push_str(&text);
                    }
                }
            }
            while let Some(chunk) = term_sub.try_recv() {
                if session_id_for_cancel.is_none()
                    || chunk.session_id.as_deref() == session_id_for_cancel.as_deref()
                {
                    progressed = true;
                }
            }
            if let Some(sid) = session_id_for_cancel.as_deref()
                && let Ok(session) = self.get_session(sid)
                && session.next_event_sequence > last_event_seq
            {
                last_event_seq = session.next_event_sequence;
                progressed = true;
            }
            if let Some(sid) = session_id_for_cancel.as_deref() {
                let (running, awaiting_approval) = self.subagent_manager.activity(sid);
                if awaiting_approval {
                    progressed = true;
                }
                if running {
                    // Delegated work has its own limits and must not use up the parent's.
                    started_at += slice_started.elapsed();
                    progressed |= subagent_sub.try_recv().is_some();
                }
            }
            if progressed {
                last_activity = Instant::now();
            }
        }

        if let Some(sid) = session_id_for_cancel.as_deref() {
            if let Ok(mut guard) = self.active_turn_ids.lock() {
                guard.remove(sid);
            }
            self.tool_router.forget_ended_turns();
        }

        if let Ok(mut guard) = self.active_tasks.lock()
            && let Some(handles) = guard.get_mut(&session_label)
        {
            handles.retain(|h| h != &handle);
            if handles.is_empty() {
                guard.remove(&session_label);
            }
        }

        if let Some(sid) = session_id_for_cancel.as_deref() {
            self.subagent_manager.flush_pending_parent_events(sid);
        }

        if let Some(err) = wait_error {
            return Err(err);
        }

        let Some(outcome) = waited_outcome else {
            if let Some(sid) = session_id_for_cancel.as_deref() {
                self.stop_work_of(sid, std::slice::from_ref(&handle), StartedBy::ThisTurn);
            } else {
                let _ = self.runtime.cancel_task(&handle);
            }
            let _ =
                self.finalize_timed_out_turn(session_id_for_cancel.as_deref(), &turn_id_for_cancel);
            self.record_failed_turn_event(
                session_id_for_cancel.as_deref(),
                &turn_id_for_cancel,
                "agent.turn_timeout",
                "agent turn timed out",
                true,
            );
            return Err(HarnessError::Runtime("agent turn timed out".into()));
        };

        let parsed = match outcome {
            TaskOutcome::Completed {
                output: Some(output),
                ..
            } => serde_json::from_value::<AgentRunResult>(output).map_err(HarnessError::from),
            TaskOutcome::Completed { output: None, .. } => Err(HarnessError::Agent(
                "agent turn completed without an output payload".into(),
            )),
            TaskOutcome::Failed { error, .. } => {
                let detail = extract_runtime_error_detail(&error);
                self.close_failed_turn(session_id_for_cancel.as_deref(), &turn_id_for_cancel);
                self.record_failed_turn_event(
                    session_id_for_cancel.as_deref(),
                    &turn_id_for_cancel,
                    &error.code,
                    &detail,
                    runtime_error_is_retryable(&error),
                );
                Err(HarnessError::Agent(format_runtime_error(&error)))
            }
            TaskOutcome::Cancelled { reason, .. } => {
                if let Some(sub) = live_sub {
                    while let Some(ev) = sub.try_recv() {
                        if ev
                            .turn_id
                            .as_deref()
                            .is_none_or(|t| t == turn_id_for_cancel)
                            && let ModelStreamEvent::MessageDelta { text, .. } = ev.event
                        {
                            accumulated_live_text.push_str(&text);
                        }
                    }
                }
                let live_partial =
                    (!accumulated_live_text.trim().is_empty()).then_some(accumulated_live_text);
                let partial_output = self.finalize_cancelled_turn(
                    session_id_for_cancel.as_deref(),
                    &turn_id_for_cancel,
                    live_partial,
                    request
                        .messages
                        .iter()
                        .rev()
                        .find(|message| message.role == AgentRole::User),
                );
                Err(HarnessError::Cancelled {
                    reason: reason.unwrap_or_else(|| "agent turn cancelled".into()),
                    partial_output,
                })
            }
            other => Err(HarnessError::Agent(format!(
                "agent turn did not complete: {other:?}"
            ))),
        };
        if let Ok(ref result) = parsed
            && let Some(sid) = session_id_for_cancel.as_deref()
        {
            // Kept when a run fails: its approvals may still be waiting for an answer.
            self.judged_calls.discard(|request| {
                request.session_id == sid && !result.pending_approvals.contains(request)
            });
            self.finalize_turn_session_anchor(sid, &result.status);
        }
        parsed
    }

    fn finalize_turn_session_anchor(&self, session_id: &str, status: &AgentRunStatus) {
        let Ok(session) = self.get_session(session_id) else {
            return;
        };
        let mut covered = session.messages.len();
        if *status == AgentRunStatus::Completed
            && session
                .messages
                .last()
                .is_some_and(|m| m.role == AgentRole::Assistant)
        {
            covered = covered.saturating_sub(1);
        }
        if let Ok(mut guard) = self.session_context_anchors.lock()
            && let Some(anchor) = guard.get_mut(session_id)
        {
            anchor.session_message_count = Some(covered);
        }
    }

    fn record_failed_turn_event(
        &self,
        session_id: Option<&str>,
        turn_id: &str,
        code: &str,
        message: &str,
        retryable: bool,
    ) {
        let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let clean_turn = turn_id.trim();
        if clean_turn.is_empty() {
            return;
        }
        let Ok(session) = self.get_session(sid) else {
            return;
        };
        if session.events.iter().any(|env| {
            matches!(
                &env.event,
                AgentEvent::Failed { turn_id: Some(tid), .. } if tid == clean_turn
            )
        }) {
            return;
        }
        let seq = session.next_event_sequence.saturating_add(1);
        let envelope = AgentEventEnvelope {
            session_id: sid.to_owned(),
            sequence: seq,
            meta: AgentEventMeta::new(format!("turn-failed-{seq}"), "lilia.harness")
                .with_turn(clean_turn),
            event: AgentEvent::Failed {
                turn_id: Some(clean_turn.to_owned()),
                error: AgentWireError {
                    code: code.to_owned(),
                    message: message.to_owned(),
                    retryable,
                },
            },
        };
        let _ = self.bundle.sessions.append(AgentSessionAppendRequest {
            session_id: sid.to_owned(),
            messages: Vec::new(),
            events: vec![envelope],
            advance_turn: false,
        });
    }

    fn finalize_cancelled_turn(
        &self,
        session_id: Option<&str>,
        turn_id: &str,
        live_partial: Option<String>,
        asked: Option<&AgentMessage>,
    ) -> Option<String> {
        self.finalize_interrupted_turn(
            session_id,
            turn_id,
            "cancelled",
            OpenCallResults::all("Tool execution was cancelled before completion."),
            live_partial,
            asked,
        )
    }

    fn finalize_timed_out_turn(&self, session_id: Option<&str>, turn_id: &str) -> Option<String> {
        self.finalize_interrupted_turn(
            session_id,
            turn_id,
            "failed",
            OpenCallResults::all("Tool execution timed out before completion."),
            None,
            None,
        )
    }

    /// `asked` is the message that began the turn. It is recorded if the turn did not get that far.
    fn finalize_interrupted_turn(
        &self,
        session_id: Option<&str>,
        turn_id: &str,
        terminal_status: &str,
        open_calls: OpenCallResults<'_>,
        live_partial: Option<String>,
        asked: Option<&AgentMessage>,
    ) -> Option<String> {
        let (partial_output, _) = self.end_turn_in_log(
            session_id?,
            turn_id,
            terminal_status,
            open_calls,
            live_partial,
            asked,
        );
        partial_output
    }

    /// The answer so far, and whether the end is in the log.
    fn end_turn_in_log(
        &self,
        sid: &str,
        turn_id: &str,
        terminal_status: &str,
        open_calls: OpenCallResults<'_>,
        live_partial: Option<String>,
        asked: Option<&AgentMessage>,
    ) -> (Option<String>, AgentResult<()>) {
        self.judged_calls
            .discard(|request| request.session_id == sid && request.turn_id == turn_id);
        // Nothing the agent loop still sends may come between or after.
        let mut settled = lock_settled(&self.settled_turns);
        let turns = settled.entry(sid.to_owned()).or_default();
        turns.insert(turn_id.to_owned());
        let answering_models = &self.adapter_middleware.answering_models;
        let mut report = None;
        let mut partial_output = None;
        let written = append_next(&self.bundle.sessions, sid, |session| {
            let asked = asked
                .filter(|_| !has_message_of(session, turn_id))
                .map(|message| AgentEventEnvelope {
                    session_id: sid.to_owned(),
                    sequence: session.next_event_sequence.saturating_add(1),
                    meta: AgentEventMeta::new(format!("unanswered:{turn_id}"), "lilia.harness")
                        .with_turn(turn_id),
                    event: AgentEvent::UserMessage {
                        turn_id: turn_id.to_owned(),
                        content: message.content.clone(),
                        metadata: message.metadata.clone(),
                    },
                });
            let mut session = Cow::Borrowed(session);
            if let Some(asked) = &asked {
                let session = session.to_mut();
                session.next_event_sequence = asked.sequence;
                session.events.push(asked.clone());
            }
            let session = session.as_ref();
            let (partial, messages, mut events) = Self::interruption_of(
                session,
                turn_id,
                terminal_status,
                open_calls,
                live_partial.clone(),
            );
            partial_output = partial;
            if report.is_none() {
                let end = format!("interrupt-{}", session.next_event_sequence + 1);
                report = answering_models.owed_by_turn(sid, turn_id, &end);
            }
            let is_end =
                |env: &AgentEventEnvelope| matches!(env.event, AgentEvent::TurnState { .. });
            let end = events.iter().position(is_end).unwrap_or(events.len());
            events.splice(end..end, report.clone());
            events.splice(0..0, asked);
            (messages, events)
        });
        (partial_output, written)
    }

    /// Ends a turn that failed without saying so in the log, because its last events were refused.
    fn close_failed_turn(&self, session_id: Option<&str>, turn_id: &str) {
        let is_open = session_id
            .and_then(|sid| self.get_session(sid).ok())
            .is_some_and(|session| {
                matches!(turn_state(&session, turn_id), Some("running" | "started"))
            });
        if is_open {
            let reason = "The turn failed before the tool completed.";
            self.finalize_interrupted_turn(
                session_id,
                turn_id,
                "failed",
                OpenCallResults::all(reason),
                None,
                None,
            );
        }
    }

    /// Records usage that belongs to no turn, unless a turn runs in the session: that numbers its
    /// events itself and would fail.
    pub(crate) fn record_usage_between_turns(&self, session_id: &str, report: AgentEventEnvelope) {
        append_between_turns(
            &self.session_turn_locks,
            &self.bundle.sessions,
            session_id,
            || Some(report),
        );
    }

    /// Called at the end of `turn_id`, while its session is still locked. The agent loops of the
    /// turns before it have stopped by now; what still answered them while it ran is recorded.
    fn forget_settled_turns_before(&self, session_id: &str, turn_id: &str) {
        let mut settled = lock_settled(&self.settled_turns);
        let Some(turns) = settled.get_mut(session_id) else {
            return;
        };
        let answering_models = &self.adapter_middleware.answering_models;
        for turn in turns.iter() {
            if let Some(report) = late_answers(answering_models, session_id, turn) {
                let _ = append_next(&self.bundle.sessions, session_id, |_| {
                    (Vec::new(), vec![report.clone()])
                });
            }
        }
        turns.retain(|turn| turn == turn_id);
        if turns.is_empty() {
            settled.remove(session_id);
        }
    }

    pub(crate) fn forget_settled_turns(&self, session_id: &str) {
        lock_settled(&self.settled_turns).remove(session_id);
    }

    /// The answer so far of a turn that is interrupted, and what completes its log.
    fn interruption_of(
        session: &AgentSession,
        turn_id: &str,
        terminal_status: &str,
        open_calls: OpenCallResults<'_>,
        live_partial: Option<String>,
    ) -> (Option<String>, Vec<AgentMessage>, Vec<AgentEventEnvelope>) {
        let sid = session.session_id.as_str();
        let mut partial = String::new();
        for env in &session.events {
            if let AgentEvent::ModelDelta {
                turn_id: ev_turn,
                text,
            } = &env.event
                && ev_turn == turn_id
            {
                partial.push_str(text);
            }
        }
        let partial_output = (!partial.trim().is_empty())
            .then_some(partial)
            .or(live_partial);

        // Collect all tool calls in this turn that started without a completion/result event.
        let completed_call_ids: BTreeSet<&str> = session
            .events
            .iter()
            .filter_map(|env| match &env.event {
                AgentEvent::ToolCallCompleted {
                    turn_id: ev_turn,
                    call_id,
                    ..
                }
                | AgentEvent::ToolResult {
                    turn_id: ev_turn,
                    call_id,
                    ..
                } if ev_turn == turn_id => Some(call_id.as_str()),
                _ => None,
            })
            .collect();

        let mut unresolved_calls: Vec<(String, String, bool)> = Vec::new();
        for env in &session.events {
            match &env.event {
                AgentEvent::ToolCallStarted {
                    turn_id: ev_turn,
                    call_id,
                    name,
                    ..
                }
                | AgentEvent::ToolCall {
                    turn_id: ev_turn,
                    call_id,
                    name,
                    ..
                } if ev_turn == turn_id
                    && !completed_call_ids.contains(call_id.as_str())
                    && !unresolved_calls.iter().any(|(id, _, _)| id == call_id) =>
                {
                    unresolved_calls.push((call_id.clone(), name.clone(), true));
                }
                _ => {}
            }
        }

        // Also pair any trailing Assistant `tool_calls` that lack a subsequent `Tool` message
        // (including pending approval/interaction tool batches cancelled mid-turn).
        if let Some(last_assistant_pos) = session
            .messages
            .iter()
            .rposition(|msg| msg.role == AgentRole::Assistant)
        {
            let replied_ids: BTreeSet<String> = session.messages[last_assistant_pos + 1..]
                .iter()
                .filter(|msg| msg.role == AgentRole::Tool)
                .filter_map(|msg| {
                    msg.metadata
                        .as_ref()
                        .and_then(|meta| meta.get("tool_call_id").or_else(|| meta.get("call_id")))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                })
                .collect();
            if let Some(meta) = session.messages[last_assistant_pos].metadata.as_ref()
                && let Some(calls) = meta.get("tool_calls").and_then(Value::as_array)
            {
                for call in calls {
                    let Some(call_id) = call
                        .get("call_id")
                        .or_else(|| call.get("id"))
                        .and_then(Value::as_str)
                    else {
                        continue;
                    };
                    if replied_ids.contains(call_id) {
                        continue;
                    }
                    let name = call
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_owned();
                    if !unresolved_calls.iter().any(|(id, _, _)| id == call_id) {
                        unresolved_calls.push((call_id.to_owned(), name, false));
                    }
                }
            }
        }

        let latest_turn_state = turn_state(session, turn_id);
        let has_turn_events = session.events.iter().any(|env| {
            env.meta.turn_id.as_deref() == Some(turn_id)
                || match &env.event {
                    AgentEvent::UserMessage {
                        turn_id: ev_turn, ..
                    }
                    | AgentEvent::TurnState {
                        turn_id: ev_turn, ..
                    }
                    | AgentEvent::ModelDelta {
                        turn_id: ev_turn, ..
                    }
                    | AgentEvent::ToolCallStarted {
                        turn_id: ev_turn, ..
                    }
                    | AgentEvent::ToolCall {
                        turn_id: ev_turn, ..
                    } => ev_turn == turn_id,
                    _ => false,
                }
        });
        let needs_terminal_state = match latest_turn_state {
            Some("started" | "running" | "waiting_approval" | "waiting_interaction") => true,
            Some(_) => false,
            None => has_turn_events || !unresolved_calls.is_empty() || partial_output.is_some(),
        };

        let mut appended_messages = Vec::new();
        let mut appended_events = Vec::new();
        if needs_terminal_state || !unresolved_calls.is_empty() {
            let mut seq = session.next_event_sequence;

            let event_user_count = session
                .events
                .iter()
                .filter(|env| matches!(env.event, AgentEvent::UserMessage { .. }))
                .count();
            let msg_user_count = session
                .messages
                .iter()
                .filter(|msg| msg.role == AgentRole::User)
                .count();
            if event_user_count > msg_user_count
                && let Some((content, metadata)) =
                    session
                        .events
                        .iter()
                        .rev()
                        .find_map(|env| match &env.event {
                            AgentEvent::UserMessage {
                                turn_id: ev_turn,
                                content,
                                metadata,
                            } if ev_turn == turn_id => Some((content.clone(), metadata.clone())),
                            _ => None,
                        })
            {
                let parts: Vec<AgentContentPart> = metadata
                    .as_ref()
                    .and_then(|m| m.get("attachment_parts"))
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                appended_messages.push(AgentMessage {
                    role: AgentRole::User,
                    content,
                    name: None,
                    metadata,
                    parts,
                });
            }

            for (call_id, tool_name, from_started_event) in &unresolved_calls {
                let reason = match from_started_event {
                    true => open_calls.begun,
                    false => open_calls.never_begun,
                };
                let mut tool_meta = serde_json::to_value(AgentToolResultMetadata {
                    call_id: call_id.clone(),
                    output_ref: None,
                    is_error: true,
                    error: Some(AgentError::new("agent.turn_interrupted", reason)),
                })
                .unwrap_or_else(|_| json!({ "call_id": call_id, "is_error": true }));
                if let Some(obj) = tool_meta.as_object_mut() {
                    obj.insert("tool_call_id".into(), json!(call_id));
                    obj.insert("interrupted".into(), json!(true));
                    obj.insert("status".into(), json!(terminal_status));
                }
                appended_messages.push(AgentMessage {
                    role: AgentRole::Tool,
                    content: reason.to_owned(),
                    name: Some(tool_name.clone()),
                    metadata: Some(tool_meta),
                    parts: Vec::new(),
                });
                if *from_started_event {
                    seq = seq.saturating_add(1);
                    appended_events.push(AgentEventEnvelope {
                        session_id: sid.to_owned(),
                        sequence: seq,
                        meta: AgentEventMeta::new(format!("interrupt-tc-{seq}"), "lilia.harness")
                            .with_turn(turn_id),
                        event: AgentEvent::ToolCallCompleted {
                            turn_id: turn_id.to_owned(),
                            call_id: call_id.clone(),
                            summary: format!("{tool_name} ({terminal_status})"),
                            details: None,
                        },
                    });
                    seq = seq.saturating_add(1);
                    appended_events.push(AgentEventEnvelope {
                        session_id: sid.to_owned(),
                        sequence: seq,
                        meta: AgentEventMeta::new(format!("interrupt-tr-{seq}"), "lilia.harness")
                            .with_turn(turn_id),
                        event: AgentEvent::ToolResult {
                            turn_id: turn_id.to_owned(),
                            call_id: call_id.clone(),
                            summary: format!("{tool_name} ({terminal_status}): {reason}"),
                            details: None,
                        },
                    });
                }
            }

            if let Some(text) = &partial_output {
                appended_messages.push(AgentMessage::assistant(text.clone()));
            }
            if needs_terminal_state {
                if terminal_status == "cancelled" {
                    seq = seq.saturating_add(1);
                    appended_events.push(AgentEventEnvelope {
                        session_id: sid.to_owned(),
                        sequence: seq,
                        meta: AgentEventMeta::new(
                            format!("interrupt-cancel-{seq}"),
                            "lilia.harness",
                        )
                        .with_turn(turn_id),
                        event: AgentEvent::Cancelled {
                            turn_id: turn_id.to_owned(),
                        },
                    });
                }
                seq = seq.saturating_add(1);
                appended_events.push(AgentEventEnvelope {
                    session_id: sid.to_owned(),
                    sequence: seq,
                    meta: AgentEventMeta::new(format!("interrupt-{seq}"), "lilia.harness")
                        .with_turn(turn_id),
                    event: AgentEvent::TurnState {
                        turn_id: turn_id.to_owned(),
                        status: terminal_status.to_owned(),
                    },
                });
            }
        }

        (partial_output, appended_messages, appended_events)
    }

    /// Tells at startup which turns of all sessions an unexpected exit left active or with dangling
    /// tool calls.
    pub(crate) fn scan_sessions(&self) -> Result<SessionScan, HarnessError> {
        let mut scan = SessionScan::default();
        for session_id in self.persistence.list_session_ids()? {
            match self.persistence.summary(&session_id) {
                Ok(summary) => scan.sessions.extend(summary.map(|(_, session)| session)),
                Err(error) => scan.failed.push((session_id, error)),
            }
        }
        Ok(scan)
    }

    pub(crate) fn missed_at_startup(&self) -> MutexGuard<'_, MissedAtStartup> {
        self.missed_at_startup
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// `listener` is called before a conversation that was missed at startup can go on, which it
    /// cannot if that fails.
    pub(crate) fn on_recovered(&self, listener: RecoveryListener) {
        *self.recovery_listener() = Some(listener);
    }

    fn recovery_listener(&self) -> MutexGuard<'_, Option<RecoveryListener>> {
        self.recovery_listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn tell_recovered(
        &self,
        conversation_id: &lilia_contracts::ConversationId,
    ) -> Result<(), HarnessError> {
        let listener = self.recovery_listener().clone();
        listener.map_or(Ok(()), |listener| listener(conversation_id))
    }

    /// Ends `turns`, which nothing works on, as cancelled. Fails if that could not be stored.
    pub(crate) fn close_turns(
        &self,
        session_id: &str,
        turns: &[String],
        reason: &str,
    ) -> Result<(), HarnessError> {
        self.close_turns_with(session_id, turns, OpenCallResults::all(reason))
    }

    /// The log of a subagent says of each call without a result whether it was begun.
    pub(crate) fn close_turns_of_subagent(
        &self,
        session_id: &str,
        turns: &[String],
    ) -> Result<(), HarnessError> {
        let open_calls = OpenCallResults {
            begun: lilia_contracts::harness_subagent_unknown_result(),
            never_begun: lilia_contracts::harness_subagent_not_run(),
        };
        self.close_turns_with(session_id, turns, open_calls)
    }

    fn close_turns_with(
        &self,
        session_id: &str,
        turns: &[String],
        open_calls: OpenCallResults<'_>,
    ) -> Result<(), HarnessError> {
        let mut closed = Ok(());
        for turn_id in turns {
            let (_, written) =
                self.end_turn_in_log(session_id, turn_id, "cancelled", open_calls, None, None);
            if let Some(error) = written.err().and_then(crate::session_store::storage_error) {
                closed = Err(error);
            }
        }
        closed
    }

    /// Ends a turn that waits for the user, because it cannot go on.
    pub(crate) fn fail_waiting_turn(
        &self,
        session_id: &str,
        turn_id: &str,
        (code, message): (&str, &str),
    ) {
        let session_id = Some(session_id);
        self.record_failed_turn_event(session_id, turn_id, code, message, false);
        self.finalize_interrupted_turn(
            session_id,
            turn_id,
            "failed",
            OpenCallResults::all(message),
            None,
            None,
        );
    }

    pub fn resolve_approval(
        &self,
        session_id: &str,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.resolve_approval_with_reasons(session_id, turn_id, decisions, HashMap::new())
    }

    pub fn resolve_approval_with_reasons(
        &self,
        session_id: &str,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
        rejection_reasons: HashMap<String, String>,
    ) -> Result<AgentRunResult, HarnessError> {
        let session = self.get_session(session_id)?;
        self.resolve_approval_with_options_and_reasons(
            session_id,
            &session.profile_id,
            turn_id,
            decisions,
            AgentPermissionMode::Ask,
            None,
            ReasoningEffort::Auto,
            rejection_reasons,
            &|| false,
        )
    }

    pub fn resolve_approval_with_profile(
        &self,
        session_id: &str,
        profile_id: &str,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
        permission_mode: AgentPermissionMode,
    ) -> Result<AgentRunResult, HarnessError> {
        self.resolve_approval_with_options(
            session_id,
            profile_id,
            turn_id,
            decisions,
            permission_mode,
            None,
            ReasoningEffort::Auto,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_approval_with_options(
        &self,
        session_id: &str,
        profile_id: &str,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
        permission_mode: AgentPermissionMode,
        model_override: Option<&str>,
        reasoning_effort: ReasoningEffort,
    ) -> Result<AgentRunResult, HarnessError> {
        self.resolve_approval_with_options_and_reasons(
            session_id,
            profile_id,
            turn_id,
            decisions,
            permission_mode,
            model_override,
            reasoning_effort,
            HashMap::new(),
            &|| false,
        )
    }

    fn apply_conversation_model_overrides_to_request(
        &self,
        session_id: &str,
        profile_id: &str,
        model_override: Option<&str>,
        reasoning_effort: ReasoningEffort,
        request: &mut AgentRunRequest,
    ) {
        let conversation_id = resolve_conversation_id_for_session(
            self.product_store.as_deref(),
            self.subagent_parent_sessions.as_ref(),
            session_id,
        );
        let conversation_effort = conversation_id
            .as_ref()
            .map(|tid| self.conversation_overrides.reasoning_effort(tid.as_str()))
            .unwrap_or(ReasoningEffort::Auto);

        let (resolved_provider, resolved_model) = self.resolve_effective_provider_and_model(
            profile_id,
            conversation_id.as_ref(),
            None,
            model_override,
        );
        request.provider_hint = resolved_provider;
        request.model = resolved_model;
        if let Some(max_tok) =
            self.model_max_output_tokens(request.provider_hint.as_deref(), request.model.as_deref())
        {
            let meta = request.metadata.get_or_insert_with(|| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("max_output_tokens".into(), json!(max_tok));
            }
        }

        let effective_effort = if reasoning_effort != ReasoningEffort::Auto {
            reasoning_effort
        } else {
            conversation_effort
        };
        if let Some(effort_val) = effective_effort.metadata_value() {
            let meta = request.metadata.get_or_insert_with(|| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("reasoningEffort".into(), json!(effort_val));
            }
        }
        if let Some(tid) = conversation_id.as_ref() {
            if let Some(temp) = self
                .conversation_overrides
                .temperature_override(tid.as_str())
            {
                let meta = request.metadata.get_or_insert_with(|| json!({}));
                if let Some(obj) = meta.as_object_mut() {
                    obj.insert("temperature".into(), json!(temp));
                }
            }
            if let Some(max_tok) = self
                .conversation_overrides
                .max_output_tokens_override(tid.as_str())
            {
                let meta = request.metadata.get_or_insert_with(|| json!({}));
                if let Some(obj) = meta.as_object_mut() {
                    obj.insert("max_output_tokens".into(), json!(max_tok));
                }
            }
            if let Some(budget) = self
                .conversation_overrides
                .thinking_budget_override(tid.as_str())
            {
                let meta = request.metadata.get_or_insert_with(|| json!({}));
                if let Some(obj) = meta.as_object_mut() {
                    obj.insert("thinking_budget_tokens".into(), json!(budget));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_approval_with_options_and_reasons(
        &self,
        session_id: &str,
        profile_id: &str,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
        permission_mode: AgentPermissionMode,
        model_override: Option<&str>,
        reasoning_effort: ReasoningEffort,
        rejection_reasons: HashMap<String, String>,
        is_stopped: &dyn Fn() -> bool,
    ) -> Result<AgentRunResult, HarnessError> {
        let denials = decisions
            .iter()
            .filter(|decision| decision.decision == PermissionDecisionKind::Rejected)
            .filter_map(|decision| {
                let reason = rejection_reasons.get(&decision.action_id)?.trim();
                (!reason.is_empty()).then(|| {
                    (
                        decision.action_id.clone(),
                        Denial::ByPerson(reason.to_owned()),
                    )
                })
            })
            .collect();
        self.resolve_approval_with_denials(
            session_id,
            profile_id,
            turn_id,
            decisions,
            permission_mode,
            model_override,
            reasoning_effort,
            denials,
            is_stopped,
        )
    }

    /// `denials` gives, by call id, the reason of each refused call that has one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_approval_with_denials(
        &self,
        session_id: &str,
        profile_id: &str,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
        permission_mode: AgentPermissionMode,
        model_override: Option<&str>,
        reasoning_effort: ReasoningEffort,
        denials: HashMap<String, Denial>,
        is_stopped: &dyn Fn() -> bool,
    ) -> Result<AgentRunResult, HarnessError> {
        if let Ok(mut guard) = self.pending_denials.lock() {
            guard.insert(session_id.to_owned(), denials.clone());
        }
        let mut request = AgentRunRequest::new(profile_id, Vec::new());
        request.session_id = Some(session_id.to_owned());
        request.turn_id = Some(turn_id.to_owned());
        request.permission_decisions = decisions;
        request.permission_mode = permission_mode;
        request.approval_denial_policy = ApprovalDenialPolicy::ContinueWithToolError;
        request.stream = true;
        self.apply_conversation_model_overrides_to_request(
            session_id,
            profile_id,
            model_override,
            reasoning_effort,
            &mut request,
        );
        let run_res = self.run_turn_unless(request, is_stopped);
        if let Ok(mut guard) = self.pending_denials.lock() {
            guard.remove(session_id);
        }
        let mut result = run_res?;
        apply_denials(&mut result.messages, &denials);
        Ok(result)
    }

    pub fn resolve_interaction(
        &self,
        session_id: &str,
        turn_id: &str,
        resolutions: Vec<InteractionResolution>,
    ) -> Result<AgentRunResult, HarnessError> {
        let session = self.get_session(session_id)?;
        self.resolve_interaction_with_profile(
            session_id,
            &session.profile_id,
            turn_id,
            resolutions,
            AgentPermissionMode::Ask,
        )
    }

    pub fn resolve_interaction_with_profile(
        &self,
        session_id: &str,
        profile_id: &str,
        turn_id: &str,
        resolutions: Vec<InteractionResolution>,
        permission_mode: AgentPermissionMode,
    ) -> Result<AgentRunResult, HarnessError> {
        self.resolve_interaction_with_options(
            session_id,
            profile_id,
            turn_id,
            resolutions,
            permission_mode,
            None,
            ReasoningEffort::Auto,
            &|| false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_interaction_with_options(
        &self,
        session_id: &str,
        profile_id: &str,
        turn_id: &str,
        resolutions: Vec<InteractionResolution>,
        permission_mode: AgentPermissionMode,
        model_override: Option<&str>,
        reasoning_effort: ReasoningEffort,
        is_stopped: &dyn Fn() -> bool,
    ) -> Result<AgentRunResult, HarnessError> {
        let mut request = AgentRunRequest::new(profile_id, Vec::new());
        request.session_id = Some(session_id.to_owned());
        request.turn_id = Some(turn_id.to_owned());
        request.interaction_resolutions = resolutions;
        request.permission_mode = permission_mode;
        request.approval_denial_policy = ApprovalDenialPolicy::ContinueWithToolError;
        request.stream = true;
        self.apply_conversation_model_overrides_to_request(
            session_id,
            profile_id,
            model_override,
            reasoning_effort,
            &mut request,
        );
        self.run_turn_unless(request, is_stopped)
    }

    pub fn interrupt_session(&self, session_id: &str) -> Result<bool, HarnessError> {
        self.interrupt(session_id, StartedBy::Anyone)
    }

    /// Leaves alone what subagents do that others started.
    pub(crate) fn interrupt_turn_of_run(&self, session_id: &str) -> Result<bool, HarnessError> {
        self.interrupt(session_id, StartedBy::Runs)
    }

    fn interrupt(&self, session_id: &str, by: StartedBy) -> Result<bool, HarnessError> {
        if let Ok(mut gens) = self.cancel_generations.lock() {
            let entry = gens.entry(session_id.to_owned()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        self.cancel_notify.notify_waiters();
        let handles = {
            let mut guard = self
                .active_tasks
                .lock()
                .map_err(|_| HarnessError::Runtime("active_tasks lock poisoned".into()))?;
            guard.remove(session_id).unwrap_or_default()
        };
        Ok(self.stop_work_of(session_id, &handles, by))
    }

    /// Whether there was something to stop. Ending a command lets the next call of the
    /// conversation start, so everything that may make calls is stopped before.
    fn stop_work_of(&self, session_id: &str, tasks: &[TaskHandle], by: StartedBy) -> bool {
        let manager = &self.subagent_manager;
        let subagents = manager.stop_calls_for_parent(session_id, by);
        let subagents = subagents.unwrap_or_default();
        let mut stopped = !subagents.is_empty();
        for task in tasks {
            stopped |= self.runtime.cancel_task(task).is_ok();
        }
        manager.cancel_stopped(&subagents);
        stopped |= self.terminal_execution_tracker.cancel_session(session_id) > 0;
        manager.end_stopped(session_id, &subagents);
        // One may have been spawned in between.
        stopped
            | manager
                .abort_for_parent(session_id, by)
                .is_ok_and(|n| n > 0)
    }

    pub fn abort_subagent(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
    ) -> Result<bool, HarnessError> {
        self.subagent_manager
            .abort_subagent(parent_session_id, subagent_id)
    }

    pub fn spawn_subagent(
        &self,
        parent_session_id: &str,
        permission_mode: AgentPermissionMode,
        request: SubagentSpawnRequest,
    ) -> Result<SubagentExecutionResult, HarnessError> {
        self.subagent_manager.spawn_for_session(
            parent_session_id,
            None,
            None,
            permission_mode,
            request,
        )
    }

    pub fn trajectory(&self, session_id: &str) -> Result<LiliaTrajectoryView, HarnessError> {
        self.trajectory_for_model(session_id, None)
    }

    pub fn trajectory_for_model(
        &self,
        session_id: &str,
        model_override: Option<&str>,
    ) -> Result<LiliaTrajectoryView, HarnessError> {
        self.trajectory_for_conversation_target(session_id, None, model_override)
    }

    pub fn trajectory_for_conversation_target(
        &self,
        session_id: &str,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> Result<LiliaTrajectoryView, HarnessError> {
        let session = self.get_session(session_id)?;
        let (provider_id, model_id) = self.prompt_resolver.resolve_effective_provider_and_model(
            &session.profile_id,
            None,
            provider_override,
            model_override,
        );
        let (limits, protocol_family) = resolve_limits_and_protocol_from_maps(
            &self.provider_protocols,
            &self.provider_context_windows,
            &self.provider_model_limits,
            provider_id.as_deref(),
            model_id.as_deref(),
        );
        let anchor_tokens = self
            .session_context_anchor(&session.session_id)
            .map(|anchor| {
                if let Some(covered) = anchor.session_message_count {
                    if covered < session.messages.len() {
                        anchor
                            .input_tokens
                            .saturating_add(estimate_messages_tokens(&session.messages[covered..]))
                    } else {
                        anchor.input_tokens
                    }
                } else {
                    anchor.input_tokens
                }
            });
        let transcript_est =
            (!session.messages.is_empty()).then(|| estimate_messages_tokens(&session.messages));

        let model = (model_id.clone(), protocol_family.clone());
        let (_, own_cost) = self.priced_usage(&session.events, &model);
        let (sub_usage, sub_cost) = self.aggregate_subagent_telemetry(&session, model);
        // As in the project overview: a sum that leaves out a part would look like the whole.
        let (own_cost, sub_cost) = own_cost.zip(sub_cost).unzip();
        let sub_cost = sub_cost.filter(|_| sub_usage.is_some());
        let mut view = LiliaTrajectoryView::from_events_with_context_telemetry(
            &session.session_id,
            &session.events,
            model_id.as_deref(),
            protocol_family.as_deref(),
            limits,
            anchor_tokens,
            transcript_est,
            sub_usage,
            sub_cost,
        );
        view.estimated_cost_usd = own_cost;
        Ok(view)
    }

    /// What the events report and its cost, `None` if a part has no price. `model` answered where
    /// the log does not say it.
    fn priced_usage(
        &self,
        events: &[AgentEventEnvelope],
        model: &PricedModel,
    ) -> (mutsuki_agent_contracts::AgentUsage, Option<f64>) {
        let mut increases = UsageIncreases::default();
        let mut used = mutsuki_agent_contracts::AgentUsage::default();
        let mut cost = Some(0.0);
        for envelope in events {
            let Some(increase) = increases.next(envelope) else {
                continue;
            };
            add_usage(&mut used, &increase);
            for (answered_by, usage) in by_answering_model(envelope, increase) {
                let (model, protocol) = self.answering_model(answered_by.as_ref(), model);
                let share = usage_cost_usd(protocol.as_deref(), model.as_deref(), &usage);
                cost = cost.zip(share).map(|(cost, share)| cost + share);
            }
        }
        (used, cost)
    }

    /// What the subagents used, if they did, and its cost, `None` if a part has no price.
    fn aggregate_subagent_telemetry(
        &self,
        parent_session: &AgentSession,
        parent_model: PricedModel,
    ) -> (Option<mutsuki_agent_contracts::AgentUsage>, Option<f64>) {
        let nodes = project_subagent_tree(&parent_session.events);
        let mut child_ids: BTreeSet<String> = nodes
            .into_iter()
            .filter_map(|node| node.child_session_id)
            .collect();
        for live in self.subagent_manager.live_nodes(&parent_session.session_id) {
            if let Some(cid) = live.child_session_id {
                child_ids.insert(cid);
            }
        }
        if child_ids.is_empty() {
            return (None, Some(0.0));
        }

        let mut total_usage = mutsuki_agent_contracts::AgentUsage::default();
        let mut total_cost = Some(0.0);
        let mut saw_any_usage = false;

        for child_sid in child_ids {
            let child = match self.find_session(&child_sid) {
                Ok(Some(child)) => child,
                Ok(None) => continue,
                Err(_) => {
                    total_cost = None;
                    continue;
                }
            };
            let model =
                self.priced_subagent_model(&SubagentModel::of(&child), parent_model.clone());
            let (child_usage, child_cost) = self.priced_usage(&child.events, &model);
            saw_any_usage |= child_usage != mutsuki_agent_contracts::AgentUsage::default();
            add_usage(&mut total_usage, &child_usage);
            total_cost = total_cost.zip(child_cost).map(|(sum, cost)| sum + cost);
        }

        (saw_any_usage.then_some(total_usage), total_cost)
    }

    pub fn global_usage_stats(&self) -> Result<crate::usage_stats::GlobalUsageStats, HarnessError> {
        self.global_usage_stats_with_session_overrides(&HashMap::new())
    }

    pub fn global_usage_stats_with_session_overrides(
        &self,
        session_overrides: &HashMap<String, (Option<String>, Option<String>)>,
    ) -> Result<crate::usage_stats::GlobalUsageStats, HarnessError> {
        let stored = self.persistence.digests()?;
        let mut session_overrides = session_overrides.clone();
        let compacted_from: HashMap<&str, &[String]> = stored
            .iter()
            .map(|session| {
                let sources = session.digest.compacted_from.as_slice();
                (session.session_id.as_str(), sources)
            })
            .collect();
        // The oldest log that names a compacted session belongs to its conversation, not a fork.
        for session in &stored {
            let Some(own) = session_overrides.get(&session.session_id).cloned() else {
                continue;
            };
            let mut open = vec![session.session_id.as_str()];
            while let Some(current) = open.pop() {
                for source in compacted_from.get(current).copied().into_iter().flatten() {
                    if !session_overrides.contains_key(source) {
                        session_overrides.insert(source.clone(), own.clone());
                        open.push(source);
                    }
                }
            }
        }
        let own_model = |session: &StoredDigest| {
            let (model_override, provider_override) = session_overrides
                .get(&session.session_id)
                .cloned()
                .unwrap_or_default();
            self.priced_model(
                &session.digest.profile_id,
                model_override,
                provider_override,
            )
        };
        // The oldest log that names a subagent is the one it was started in.
        let mut parents: HashMap<&str, &StoredDigest> = HashMap::new();
        for session in &stored {
            for (child, _) in &session.digest.subagent_sessions {
                parents.entry(child).or_insert(session);
            }
        }
        let protocol_of = |provider: &str| self.protocol_for_provider(provider);
        let inputs: Vec<crate::usage_stats::SessionUsageInput<'_>> = stored
            .iter()
            .map(|session| {
                let (model_id, protocol_family) = match parents.get(session.session_id.as_str()) {
                    Some(parent) => self
                        .priced_subagent_model(&session.digest.subagent_model, own_model(parent)),
                    None => own_model(session),
                };
                crate::usage_stats::SessionUsageInput {
                    session_id: &session.session_id,
                    digest: &session.digest,
                    updated_at_ms: session.updated_at_ms,
                    model_id,
                    protocol_family,
                    protocol_of: &protocol_of,
                }
            })
            .collect();
        let now_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        let tz_offset_secs = self.persistence.local_utc_offset_secs();
        Ok(crate::usage_stats::compute_global_usage_stats(
            &inputs,
            now_unix_ms,
            tz_offset_secs,
            crate::usage_stats::DEFAULT_USAGE_HEATMAP_WEEKS,
        ))
    }

    pub(crate) fn answering_model(
        &self,
        answered_by: Option<&AnsweredBy>,
        otherwise: &PricedModel,
    ) -> PricedModel {
        crate::answered_by::priced_model(answered_by, otherwise, |provider| {
            self.protocol_for_provider(provider)
        })
    }

    /// The model that is chosen now for a session, and its protocol. Applies where the log does not
    /// say which model answered.
    pub(crate) fn priced_model(
        &self,
        profile_id: &str,
        model_override: Option<String>,
        provider_override: Option<String>,
    ) -> PricedModel {
        let provider_id = provider_override
            .filter(|provider| !provider.trim().is_empty())
            .or_else(|| self.effective_provider_for_profile(profile_id));
        let configured_model = || {
            let models = self.provider_models.lock().ok()?;
            models.get(provider_id.as_ref()?).cloned()
        };
        let model_id = model_override
            .map(|model| model.trim().to_owned())
            .filter(|model| !model.is_empty())
            .or_else(configured_model)
            .or_else(|| self.effective_model_for_profile(profile_id));
        let protocol_family = provider_id
            .as_deref()
            .and_then(|provider| self.protocol_for_provider(provider));
        (model_id, protocol_family)
    }

    /// Like `priced_model`, for a subagent of a session that has the price of `parent`.
    pub(crate) fn priced_subagent_model(
        &self,
        ran_on: &SubagentModel,
        parent: PricedModel,
    ) -> PricedModel {
        match ran_on {
            SubagentModel::Recorded(answered_by) => {
                self.answering_model(Some(answered_by), &parent)
            }
            SubagentModel::Inherited => parent,
            SubagentModel::Unknown => (None, None),
        }
    }

    pub fn pending_approvals(
        &self,
        session_id: &str,
    ) -> Result<Vec<PermissionRequest>, HarnessError> {
        let session = self.get_session(session_id)?;
        Ok(pending_approvals_from_events(&session.events))
    }

    pub fn pending_interactions(
        &self,
        session_id: &str,
    ) -> Result<Vec<InteractionRequest>, HarnessError> {
        let session = self.get_session(session_id)?;
        Ok(pending_interactions_from_events(&session.events))
    }

    pub fn subagents(&self, session_id: &str) -> Result<Vec<SubagentNode>, HarnessError> {
        let session = self.get_session(session_id)?;
        let persisted = project_subagent_tree(&session.events);
        Ok(self
            .subagent_manager
            .merge_live_nodes(session_id, persisted))
    }

    pub fn subscribe_subagent_live(&self) -> crate::SubagentLiveSubscription {
        self.subagent_manager.subscribe_live()
    }

    pub fn set_subagent_approval_broker(
        &self,
        broker: Option<Arc<dyn crate::SubagentApprovalBroker>>,
    ) {
        self.subagent_manager.set_approval_broker(broker);
    }

    pub fn discover_custom_agents(&self, session_id: &str) -> Vec<crate::CustomAgentDefinition> {
        self.subagent_manager.discover_custom_agents(session_id)
    }

    /// Migrates an existing durable session onto `new_profile_id` when the user switches
    /// [`LiliaMode`] or toggles Plan Mode. If the session already uses `new_profile_id`,
    /// returns it untouched without creating a new session.
    pub fn rebind_session_profile(
        &self,
        source_session_id: &str,
        new_profile_id: &str,
    ) -> Result<AgentSession, HarnessError> {
        let source = self.get_session(source_session_id)?;
        if source.profile_id == new_profile_id {
            return Ok(source);
        }
        let target_session_id = format!("sess-{}", uuid::Uuid::new_v4());
        let created = self
            .bundle
            .sessions
            .create(AgentSessionCreateRequest {
                session_id: Some(target_session_id.clone()),
                profile_id: new_profile_id.to_owned(),
                title: source.title.clone(),
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;

        if source.messages.is_empty() && source.events.is_empty() {
            self.migrate_active_session_skills(source_session_id, &target_session_id);
            return Ok(created);
        }

        let target_injections =
            self.session_target_prefix_injections(source_session_id, new_profile_id);
        let mut messages = rewrite_messages_session_id(&source.messages, &target_session_id);
        rewrite_messages_context_injections(
            &mut messages,
            &target_injections,
            self.can_read_principles(new_profile_id),
        );
        let events = rewrite_events_session_id(&source.events, &target_session_id);
        let appended = self
            .bundle
            .sessions
            .append(AgentSessionAppendRequest {
                session_id: target_session_id.clone(),
                messages,
                events,
                advance_turn: source.turn_count > 0,
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let _ = self
            .checkpoint_store
            .clone_session_checkpoints(source_session_id, &target_session_id);
        self.migrate_active_session_skills(source_session_id, &target_session_id);
        Ok(appended)
    }

    /// Creates a new durable session containing a compacted summary + preserved recent turns,
    /// leaving the original source session untouched as durable history.
    pub fn create_compacted_session(
        &self,
        profile_id: &str,
        title: Option<String>,
        messages: Vec<AgentMessage>,
        events: Vec<AgentEventEnvelope>,
    ) -> Result<AgentSession, HarnessError> {
        let target_session_id = format!("sess-compact-{}", uuid::Uuid::new_v4());
        let created = self
            .bundle
            .sessions
            .create(AgentSessionCreateRequest {
                session_id: Some(target_session_id.clone()),
                profile_id: profile_id.to_owned(),
                title,
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;

        if messages.is_empty() && events.is_empty() {
            return Ok(created);
        }

        let has_user_messages = messages.iter().any(|msg| msg.role == AgentRole::User);
        let events = rewrite_events_session_id(&events, &target_session_id);
        self.bundle
            .sessions
            .append(AgentSessionAppendRequest {
                session_id: target_session_id,
                messages,
                events,
                advance_turn: has_user_messages,
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    /// Runs an ephemeral single-step non-tool model turn to semantically summarize earlier
    /// conversation history for context compaction.
    pub fn summarize_messages_with_model(
        &self,
        profile_id: &str,
        prompt: &str,
    ) -> Result<String, HarnessError> {
        self.summarize_messages_with_model_override(profile_id, prompt, None)
    }

    pub fn summarize_messages_with_model_override(
        &self,
        profile_id: &str,
        prompt: &str,
        model_override: Option<&str>,
    ) -> Result<String, HarnessError> {
        self.summarize_messages_with_model_override_for_session(
            None,
            profile_id,
            prompt,
            model_override,
        )
    }

    pub fn summarize_messages_with_model_override_for_session(
        &self,
        session_id: Option<&str>,
        profile_id: &str,
        prompt: &str,
        model_override: Option<&str>,
    ) -> Result<String, HarnessError> {
        self.summarize_messages_with_target_for_session(
            session_id,
            profile_id,
            prompt,
            None,
            model_override,
            None,
            None,
        )
    }

    /// `counted_as` names the request if its session pays for it; `take_usage_of` then reports it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn summarize_messages_with_target_for_session(
        &self,
        session_id: Option<&str>,
        profile_id: &str,
        prompt: &str,
        provider_override: Option<&str>,
        model_override: Option<&str>,
        max_output_tokens: Option<u64>,
        counted_as: Option<&str>,
    ) -> Result<String, HarnessError> {
        let cancel_target = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|sid| (sid.to_owned(), self.session_cancel_generation(sid)));
        let (provider_hint, resolved_model_opt) =
            self.prompt_resolver.resolve_effective_provider_and_model(
                profile_id,
                None,
                provider_override,
                model_override,
            );
        let resolved_model = resolved_model_opt.unwrap_or_else(|| "deepseek-chat".to_owned());
        let mut gen_req = mutsuki_agent_contracts::AgentModelGenerateRequest::new(
            resolved_model,
            vec![
                AgentMessage::system(lilia_contracts::harness_compaction_system_instruction()),
                AgentMessage::user(prompt),
            ],
        );
        gen_req.provider_hint = provider_hint;
        gen_req.max_output_tokens = max_output_tokens.filter(|&n| n > 0);
        gen_req.tools = Vec::new();
        gen_req.tools_explicit = true;
        if let Some(counted_as) = counted_as {
            gen_req.session_id = session_id.map(str::to_owned);
            gen_req.turn_id = Some(counted_as.to_owned());
            gen_req.metadata = Some(json!({ "context_compaction": true }));
        }

        let model_gateway = self.bundle.model.clone();
        let timeout = self.turn_timeout;
        let cancel_generations = Arc::clone(&self.cancel_generations);
        let cancel_notify = Arc::clone(&self.cancel_notify);
        let run_async =
            move || -> Result<mutsuki_agent_contracts::AgentModelGenerateResult, HarnessError> {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| {
                        HarnessError::Runtime(format!("compaction runtime init failed: {err}"))
                    })?;
                rt.block_on(async {
                let is_cancelled = || {
                    cancel_target.as_ref().is_some_and(|(sid, initial_gen)| {
                        cancel_generations
                            .lock()
                            .ok()
                            .and_then(|guard| guard.get(sid).copied())
                            .unwrap_or(0)
                            != *initial_gen
                    })
                };
                if is_cancelled() {
                    return Err(HarnessError::Cancelled {
                        reason: "model compaction cancelled".into(),
                        partial_output: None,
                    });
                }
                let gen_fut = tokio::time::timeout(timeout, model_gateway.generate_async(gen_req));
                let cancel_fut = async {
                    if cancel_target.is_none() {
                        std::future::pending::<()>().await;
                        return;
                    }
                    loop {
                        let notified = cancel_notify.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        if is_cancelled() {
                            return;
                        }
                        notified.await;
                    }
                };
                tokio::select! {
                    biased;
                    _ = cancel_fut => Err(HarnessError::Cancelled {
                        reason: "model compaction cancelled".into(),
                        partial_output: None,
                    }),
                    res = gen_fut => res
                        .map_err(|_| HarnessError::Runtime("model compaction timed out".into()))?
                        .map_err(|err| HarnessError::Agent(format!("{}: {}", err.code, err.message))),
                }
            })
            };

        let result = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|s| {
                s.spawn(run_async).join().map_err(|_| {
                    HarnessError::Runtime("model compaction worker thread panicked".into())
                })?
            })?
        } else {
            run_async()?
        };

        let summary = result.message.content.trim();
        if summary.is_empty() {
            return Err(HarnessError::Agent(
                "model compaction returned an empty summary".into(),
            ));
        }
        Ok(summary.to_owned())
    }

    /// The usage event for what was requested as `counted_as`, to be placed in a log.
    pub(crate) fn take_usage_of(
        &self,
        session_id: &str,
        counted_as: &str,
    ) -> Option<AgentEventEnvelope> {
        let answering_models = &self.adapter_middleware.answering_models;
        answering_models.owed(session_id, counted_as, counted_as)
    }

    pub fn clone_checkpoints_to_session(
        &self,
        source_session_id: &str,
        target_session_id: &str,
    ) -> Result<usize, HarnessError> {
        self.checkpoint_store
            .clone_session_checkpoints(source_session_id, target_session_id)
    }

    pub fn fork_session(
        &self,
        source_session_id: &str,
        target_session_id: &str,
        at_event_sequence: Option<u64>,
    ) -> Result<AgentSession, HarnessError> {
        self.fork_session_with_profile(
            source_session_id,
            target_session_id,
            at_event_sequence,
            None,
        )
    }

    pub fn fork_session_with_profile(
        &self,
        source_session_id: &str,
        target_session_id: &str,
        at_event_sequence: Option<u64>,
        profile_id_override: Option<&str>,
    ) -> Result<AgentSession, HarnessError> {
        let source = self.get_session(source_session_id)?;
        let target_profile_id = profile_id_override.unwrap_or(&source.profile_id);
        let needs_profile_rebind = target_profile_id != source.profile_id;

        let Some(seq) = at_event_sequence else {
            let forked = if !needs_profile_rebind {
                self.bundle
                    .sessions
                    .fork(AgentSessionForkRequest {
                        source_session_id: source_session_id.to_owned(),
                        target_session_id: target_session_id.to_owned(),
                        title: None,
                        through_turn_id: None,
                    })
                    .map_err(|err| HarnessError::Agent(err.to_string()))?
            } else {
                let created = self
                    .bundle
                    .sessions
                    .create(AgentSessionCreateRequest {
                        session_id: Some(target_session_id.to_owned()),
                        profile_id: target_profile_id.to_owned(),
                        title: source.title.clone(),
                    })
                    .map_err(|err| HarnessError::Agent(err.to_string()))?;
                if source.messages.is_empty() && source.events.is_empty() {
                    created
                } else {
                    let target_injections =
                        self.session_target_prefix_injections(source_session_id, target_profile_id);
                    let mut messages =
                        rewrite_messages_session_id(&source.messages, target_session_id);
                    rewrite_messages_context_injections(
                        &mut messages,
                        &target_injections,
                        self.can_read_principles(target_profile_id),
                    );
                    let events = rewrite_events_session_id(&source.events, target_session_id);
                    self.bundle
                        .sessions
                        .append(AgentSessionAppendRequest {
                            session_id: target_session_id.to_owned(),
                            messages,
                            events,
                            advance_turn: source.turn_count > 0,
                        })
                        .map_err(|err| HarnessError::Agent(err.to_string()))?
                }
            };
            let _ = self
                .checkpoint_store
                .clone_session_checkpoints(source_session_id, target_session_id);
            self.migrate_active_session_skills(source_session_id, target_session_id);
            return Ok(forked);
        };

        if seq == 0 || seq > source.next_event_sequence {
            return Err(HarnessError::Agent(format!(
                "fork event sequence {seq} is out of bounds (max {})",
                source.next_event_sequence
            )));
        }

        let allowed_turn_ids = turn_ids_through_sequence(&source.events, seq);

        if !needs_profile_rebind
            && let Some(turn_id) = source
                .events
                .iter()
                .find(|env| env.sequence == seq)
                .and_then(|env| env.meta.turn_id.as_deref())
        {
            let max_turn_seq = source
                .events
                .iter()
                .filter(|env| env.meta.turn_id.as_deref() == Some(turn_id))
                .map(|env| env.sequence)
                .max();
            if max_turn_seq == Some(seq) {
                let forked = self
                    .bundle
                    .sessions
                    .fork(AgentSessionForkRequest {
                        source_session_id: source_session_id.to_owned(),
                        target_session_id: target_session_id.to_owned(),
                        title: None,
                        through_turn_id: Some(turn_id.to_owned()),
                    })
                    .map_err(|err| HarnessError::Agent(err.to_string()))?;
                let _ = self.checkpoint_store.clone_session_checkpoints_filtered(
                    source_session_id,
                    target_session_id,
                    Some(&allowed_turn_ids),
                );
                return Ok(forked);
            }
        }

        let sliced_events: Vec<_> = source
            .events
            .iter()
            .filter(|env| env.sequence <= seq)
            .cloned()
            .collect();
        let events = rewrite_events_session_id(&sliced_events, target_session_id);
        let user_turn_count = events
            .iter()
            .filter(|env| matches!(env.event, AgentEvent::UserMessage { .. }))
            .count();

        let mut messages = rewrite_messages_session_id(
            &slice_messages_for_user_turns(&source.messages, user_turn_count),
            target_session_id,
        );
        if needs_profile_rebind {
            let target_injections =
                self.session_target_prefix_injections(source_session_id, target_profile_id);
            rewrite_messages_context_injections(
                &mut messages,
                &target_injections,
                self.can_read_principles(target_profile_id),
            );
        }
        let created = self
            .bundle
            .sessions
            .create(AgentSessionCreateRequest {
                session_id: Some(target_session_id.to_owned()),
                profile_id: target_profile_id.to_owned(),
                title: source.title.clone(),
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        if created.turn_count > 0 {
            return Err(HarnessError::Agent(format!(
                "target session `{target_session_id}` already exists"
            )));
        }

        if messages.is_empty() && events.is_empty() {
            self.migrate_active_session_skills(source_session_id, target_session_id);
            return Ok(created);
        }

        let forked = self
            .bundle
            .sessions
            .append(AgentSessionAppendRequest {
                session_id: target_session_id.to_owned(),
                messages,
                events,
                advance_turn: user_turn_count > 0,
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        let _ = self.checkpoint_store.clone_session_checkpoints_filtered(
            source_session_id,
            target_session_id,
            Some(&allowed_turn_ids),
        );
        self.migrate_active_session_skills(source_session_id, target_session_id);
        Ok(forked)
    }
}

fn default_lilia_home(sessions_db_path: &Path) -> PathBuf {
    sessions_db_path
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn default_plan_modes_path(sessions_db_path: &Path) -> PathBuf {
    sessions_db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("plan_modes.json")
}

fn default_permission_modes_path(sessions_db_path: &Path) -> PathBuf {
    sessions_db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("permission_modes.json")
}

fn default_permission_rules_path(lilia_home: &Path, sessions_db_path: &Path) -> PathBuf {
    if lilia_home.as_os_str().is_empty() {
        sessions_db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("permission_rules.json")
    } else {
        lilia_home.join("permission_rules.json")
    }
}

fn default_conversation_overrides_path(lilia_home: &Path, sessions_db_path: &Path) -> PathBuf {
    if lilia_home.as_os_str().is_empty() {
        sessions_db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("task_overrides.json")
    } else {
        lilia_home.join("task_overrides.json")
    }
}

fn is_builtin_profile_id(profile_id: &str) -> bool {
    builtin_mode_for_profile_id(profile_id.trim()).is_some()
}

fn turn_ids_through_sequence(events: &[AgentEventEnvelope], max_seq: u64) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for env in events {
        if env.sequence > max_seq {
            break;
        }
        if let Some(tid) = env.meta.turn_id.as_deref()
            && !tid.is_empty()
        {
            ids.insert(tid.to_owned());
        }
        match &env.event {
            AgentEvent::UserMessage { turn_id, .. }
            | AgentEvent::TurnState { turn_id, .. }
            | AgentEvent::ToolCallStarted { turn_id, .. }
                if !turn_id.is_empty() =>
            {
                ids.insert(turn_id.clone());
            }
            _ => {}
        }
    }
    ids
}

fn rewrite_events_session_id(
    events: &[AgentEventEnvelope],
    target_session_id: &str,
) -> Vec<AgentEventEnvelope> {
    events
        .iter()
        .cloned()
        .map(|mut env| {
            env.session_id = target_session_id.to_owned();
            match &mut env.event {
                AgentEvent::ApprovalRequest { request } => {
                    request.session_id = target_session_id.to_owned();
                }
                AgentEvent::InteractionRequested { interaction, .. } => {
                    interaction.session_id = target_session_id.to_owned();
                }
                AgentEvent::InteractionResolved { resolution, .. } => {
                    resolution.session_id = target_session_id.to_owned();
                }
                _ => {}
            }
            env
        })
        .collect()
}

fn rewrite_messages_context_injections(
    messages: &mut [AgentMessage],
    target_injections: &[AgentMessageContextInjection],
    can_read_principles: bool,
) {
    for msg in messages {
        if let Some(meta) = msg.metadata.as_mut().and_then(|v| v.as_object_mut())
            && let Some(before) = meta.remove(AGENT_MESSAGE_CONTEXT_INJECTIONS_META)
        {
            // The principles and the memories do not belong to the profile. A turn that waits for
            // an approval goes on with those it began with, but without a list that names a tool
            // it no longer has.
            let mut kept: Vec<AgentMessageContextInjection> =
                serde_json::from_value(before).unwrap_or_default();
            kept.retain(|injection| {
                is_memory_source(&injection.source_kind)
                    || injection.source_kind == PRINCIPLE_SOURCE
                        && (can_read_principles || injection.source_id != OTHER_PRINCIPLES)
            });
            let injections: Vec<_> = target_injections.iter().chain(&kept).collect();
            if !injections.is_empty()
                && let Ok(encoded) = serde_json::to_value(injections)
            {
                meta.insert(AGENT_MESSAGE_CONTEXT_INJECTIONS_META.to_owned(), encoded);
            }
        }
    }
}

fn rewrite_messages_session_id(
    messages: &[AgentMessage],
    target_session_id: &str,
) -> Vec<AgentMessage> {
    messages
        .iter()
        .cloned()
        .map(|mut msg| {
            if let Some(meta) = msg.metadata.as_mut().and_then(|v| v.as_object_mut()) {
                for key in ["pending_approvals", "pending_interactions"] {
                    if let Some(items) = meta.get_mut(key).and_then(|v| v.as_array_mut()) {
                        for item in items {
                            if let Some(obj) = item.as_object_mut()
                                && obj.contains_key("session_id")
                            {
                                obj.insert(
                                    "session_id".to_owned(),
                                    serde_json::Value::String(target_session_id.to_owned()),
                                );
                            }
                        }
                    }
                }
            }
            msg
        })
        .collect()
}

/// Renders `url` in a throwaway background tab and returns its visible text.
fn render_page_text_with_browser(
    sessions: &BrowserSessionManager,
    policy: lilia_plugin_web::SsrfPolicy,
    url: &str,
) -> Result<String, lilia_plugin_web::WebError> {
    const SETTLE_POLLS: usize = 12;
    const SETTLE_INTERVAL: Duration = Duration::from_millis(400);
    let failed = |message: String| lilia_plugin_web::WebError::Http {
        status: None,
        message,
    };
    let (Ok(project_id), Ok(conversation_id)) = (
        lilia_contracts::ProjectId::new("web-fetch"),
        lilia_contracts::ConversationId::new("web-fetch"),
    ) else {
        return Err(failed("invalid render scope".into()));
    };
    let scope = lilia_contracts::BrowserScope {
        project_id,
        conversation_id,
        tab_id: format!("render-{}", uuid::Uuid::new_v4()),
    };
    sessions
        .open_scope(&scope)
        .map_err(|err| failed(err.to_string()))?;
    let rendered = (|| {
        sessions
            .navigate(&scope, url)
            .map_err(|err| failed(err.to_string()))?;
        let mut last = String::new();
        for _ in 0..SETTLE_POLLS {
            std::thread::sleep(SETTLE_INTERVAL);
            let state = sessions
                .observe(&scope)
                .map_err(|err| failed(err.to_string()))?;
            lilia_plugin_web::validate_public_url(&state.page.url, policy)?;
            let text = sessions.page_text_excerpt(&scope).unwrap_or_default();
            if !text.trim().is_empty() && text == last {
                break;
            }
            last = text;
        }
        Ok(last)
    })();
    let _ = sessions.close_scope(&scope);
    rendered
}

fn default_browser_artifacts_dir(sessions_db_path: &Path) -> PathBuf {
    sessions_db_path
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("."))
        .join("artifacts")
        .join("browser")
}

fn builtin_mode_for_profile_id(profile_id: &str) -> Option<LiliaMode> {
    let base = crate::plan_mode::base_profile_id_for(profile_id);
    base.strip_prefix("lilia.profile.")
        .and_then(LiliaMode::from_str_id)
}

fn filter_profile_context_providers(
    profile: &AgentRuntimeProfile,
    mounted: &BTreeSet<String>,
    user_context_providers: &[String],
) -> AgentRuntimeProfile {
    let mut filtered = profile.clone();
    let mut seen = BTreeSet::new();
    let mut next_ids = Vec::with_capacity(filtered.context.provider_ids.len());
    for id in filtered.context.provider_ids {
        if mounted.contains(&id) && seen.insert(id.clone()) {
            next_ids.push(id);
        }
    }
    let is_minimal = builtin_mode_for_profile_id(&profile.profile_id) == Some(LiliaMode::Minimal)
        || next_ids.is_empty();
    if !is_minimal {
        for cp in user_context_providers {
            if mounted.contains(cp) && seen.insert(cp.clone()) {
                next_ids.push(cp.clone());
            }
        }
    }
    filtered.context.provider_ids = next_ids;
    filtered
}

fn slice_messages_for_user_turns(
    messages: &[AgentMessage],
    user_turns: usize,
) -> Vec<AgentMessage> {
    if user_turns == 0 {
        return Vec::new();
    }
    let mut seen_users = 0usize;
    let mut out = Vec::new();
    for message in messages {
        if message.role == AgentRole::User {
            if seen_users == user_turns {
                break;
            }
            seen_users += 1;
        }
        out.push(message.clone());
    }
    out
}

type UnwrappedProviderOptions<'a> = (
    &'a LiliaProviderConfig,
    Vec<String>,
    Option<String>,
    BTreeMap<String, String>,
    Option<u64>,
    BTreeMap<String, LiliaModelLimits>,
);

fn unwrap_provider_options(config: &LiliaProviderConfig) -> UnwrappedProviderOptions<'_> {
    let mut current = config;
    let mut models = Vec::new();
    let mut proxy_url = None;
    let mut custom_headers = BTreeMap::new();
    let mut context_window_override = None;
    let mut model_limits = BTreeMap::new();
    while let LiliaProviderConfig::WithOptions {
        base,
        models: extra_models,
        proxy_url: extra_proxy,
        custom_headers: extra_headers,
        context_window_override: extra_cw,
        model_limits: extra_limits,
    } = current
    {
        for (model, limits) in extra_limits {
            model_limits.entry(model.clone()).or_insert(*limits);
        }
        for m in extra_models {
            let trimmed = m.trim();
            if !trimmed.is_empty() && !models.iter().any(|existing| existing == trimmed) {
                models.push(trimmed.to_owned());
            }
        }
        if proxy_url.is_none() {
            proxy_url = extra_proxy
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned);
        }
        for (k, v) in extra_headers {
            custom_headers.entry(k.clone()).or_insert_with(|| v.clone());
        }
        if context_window_override.is_none() {
            context_window_override = *extra_cw;
        }
        current = base;
    }
    (
        current,
        models,
        proxy_url,
        custom_headers,
        context_window_override,
        model_limits,
    )
}

fn provider_is_real_remote(config: &LiliaProviderConfig) -> bool {
    let mut current = config;
    while let LiliaProviderConfig::WithOptions { base, .. } = current {
        current = base;
    }
    let endpoint = match current {
        LiliaProviderConfig::OpenAi { endpoint, .. }
        | LiliaProviderConfig::OpenAiResponses { endpoint, .. }
        | LiliaProviderConfig::Anthropic { endpoint, .. }
        | LiliaProviderConfig::Gemini { endpoint, .. } => endpoint.as_str(),
        LiliaProviderConfig::Adapter { .. } | LiliaProviderConfig::WithOptions { .. } => {
            return false;
        }
    };
    let lower = endpoint.trim().to_ascii_lowercase();
    let host_part = lower
        .split("://")
        .nth(1)
        .unwrap_or(&lower)
        .split('/')
        .next()
        .unwrap_or("");
    let host = if host_part.starts_with('[') {
        host_part
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        host_part.split(':').next().unwrap_or("")
    };
    !host.is_empty()
        && host != "127.0.0.1"
        && host != "localhost"
        && host != "::1"
        && host != "0.0.0.0"
}

fn extract_memories_via_model_gateway(
    gateway: &ModelGateway,
    provider_models: &Mutex<BTreeMap<String, String>>,
    provider_remote_flags: &Mutex<BTreeMap<String, bool>>,
    user_prompt: &str,
    assistant_reply: &str,
) -> Result<Vec<crate::ExtractedMemoryCandidate>, HarnessError> {
    if user_prompt.trim().len() + assistant_reply.trim().len() < 24 {
        return Ok(Vec::new());
    }
    let provider_id = gateway.default_provider();
    if provider_id.trim().is_empty() {
        return Ok(Vec::new());
    }
    let is_real_remote = provider_remote_flags
        .lock()
        .ok()
        .and_then(|g| g.get(&provider_id).copied())
        .unwrap_or(false);
    if !is_real_remote {
        return Ok(Vec::new());
    }
    let model = provider_models
        .lock()
        .ok()
        .and_then(|g| g.get(&provider_id).cloned())
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| "deepseek-chat".to_owned());

    let extraction_prompt = format!(
        "Extract up to 3 durable user preferences, conventions, or project facts worth remembering across future sessions from this exchange.\nReturn ONLY a compact JSON array of objects with keys \"title\", \"content\", and \"tags\" (array of lowercase strings), or [] if nothing durable.\n\nUser:\n{}\n\nAssistant:\n{}",
        user_prompt.chars().take(1200).collect::<String>(),
        assistant_reply.chars().take(1200).collect::<String>()
    );
    let mut req = AgentModelGenerateRequest::new(
        model,
        vec![
            AgentMessage::system(
                "You extract durable technical preferences/facts into strict JSON array format only.",
            ),
            AgentMessage::user(extraction_prompt),
        ],
    );
    req.provider_hint = Some(provider_id);
    req.temperature = Some(0.0);
    req.max_output_tokens = Some(512);

    let gw = gateway.clone();
    let resp = gw.generate(req).ok();

    let Some(resp) = resp else {
        return Ok(Vec::new());
    };
    let text = resp.message.content.trim();
    let trimmed = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .map(|s| s.trim().trim_end_matches("```").trim())
        .unwrap_or(text);
    let Ok(parsed) = serde_json::from_str::<Vec<Value>>(trimmed) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for item in parsed.into_iter().take(4) {
        let Some(title) = item.get("title").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(content) = item.get("content").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if title.is_empty() || content.is_empty() {
            continue;
        }
        let tags: Vec<String> = item
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_ascii_lowercase()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        out.push(crate::ExtractedMemoryCandidate {
            title: title.to_owned(),
            content: content.to_owned(),
            tags,
        });
    }
    Ok(out)
}

fn provider_protocol_hint(config: &LiliaProviderConfig) -> String {
    let (base, ..) = unwrap_provider_options(config);
    match base {
        LiliaProviderConfig::OpenAi { .. } => "openai.chat-completions".to_owned(),
        LiliaProviderConfig::OpenAiResponses { .. } => "openai.responses".to_owned(),
        LiliaProviderConfig::Anthropic { .. } => "anthropic.messages".to_owned(),
        LiliaProviderConfig::Gemini { .. } => GEMINI_PROTOCOL.to_owned(),
        LiliaProviderConfig::Adapter {
            descriptor,
            adapter,
            ..
        } => {
            let proto = adapter.descriptor().protocol.trim();
            if !proto.is_empty() {
                proto.to_owned()
            } else {
                descriptor.adapter_id.clone()
            }
        }
        LiliaProviderConfig::WithOptions { .. } => unreachable!("unwrapped above"),
    }
}

fn provider_meta(config: &LiliaProviderConfig) -> (String, Option<String>, bool) {
    let (base, extra_models, ..) = unwrap_provider_options(config);
    match base {
        LiliaProviderConfig::OpenAi {
            provider_id,
            model,
            set_as_default,
            ..
        }
        | LiliaProviderConfig::OpenAiResponses {
            provider_id,
            model,
            set_as_default,
            ..
        }
        | LiliaProviderConfig::Anthropic {
            provider_id,
            model,
            set_as_default,
            ..
        }
        | LiliaProviderConfig::Gemini {
            provider_id,
            model,
            set_as_default,
            ..
        } => (provider_id.clone(), Some(model.clone()), *set_as_default),
        LiliaProviderConfig::Adapter {
            descriptor,
            set_as_default,
            ..
        } => (
            descriptor.provider_id.clone(),
            descriptor
                .models
                .keys()
                .next()
                .cloned()
                .or_else(|| extra_models.into_iter().next()),
            *set_as_default,
        ),
        LiliaProviderConfig::WithOptions { .. } => unreachable!("unwrapped above"),
    }
}

fn lookup_provider_model_limits(
    provider_model_limits: &Mutex<BTreeMap<String, BTreeMap<String, LiliaModelLimits>>>,
    provider_id: &str,
    model_id: &str,
) -> Option<LiliaModelLimits> {
    let pid = provider_id.trim();
    let mid = model_id.trim();
    if pid.is_empty() || mid.is_empty() {
        return None;
    }
    let guard = provider_model_limits.lock().ok()?;
    let map = guard.get(pid)?;
    if let Some(exact) = map.get(mid) {
        return Some(*exact);
    }
    fn strip_vendor(raw: &str) -> &str {
        raw.rsplit_once('/').map_or(raw, |(_, tail)| tail)
    }
    let mid_tail = strip_vendor(mid);
    map.iter()
        .find(|(key, _)| {
            let k = key.trim();
            k.eq_ignore_ascii_case(mid) || strip_vendor(k).eq_ignore_ascii_case(mid_tail)
        })
        .map(|(_, limits)| *limits)
}

pub(crate) fn resolve_limits_and_protocol_from_maps(
    provider_protocols: &Mutex<BTreeMap<String, String>>,
    provider_context_windows: &Mutex<BTreeMap<String, u64>>,
    provider_model_limits: &Mutex<BTreeMap<String, BTreeMap<String, LiliaModelLimits>>>,
    provider_id: Option<&str>,
    model_id: Option<&str>,
) -> (ResolvedModelLimits, Option<String>) {
    let clean_provider = provider_id.map(str::trim).filter(|p| !p.is_empty());
    let clean_model = model_id.map(str::trim).filter(|m| !m.is_empty());
    let protocol_family = clean_provider.and_then(|pid| {
        provider_protocols
            .lock()
            .ok()
            .and_then(|guard| guard.get(pid).cloned())
    });
    let model_limits = clean_provider
        .zip(clean_model)
        .and_then(|(pid, mid)| lookup_provider_model_limits(provider_model_limits, pid, mid));
    let provider_cw = clean_provider.and_then(|pid| {
        provider_context_windows
            .lock()
            .ok()
            .and_then(|guard| guard.get(pid).copied())
    });
    let resolved = resolve_model_limits(
        clean_model,
        model_limits.and_then(|l| l.context_window),
        provider_cw,
        model_limits.and_then(|l| l.max_output_tokens),
    );
    (resolved, protocol_family)
}

fn maybe_start_proxy_bridge(
    endpoint: &str,
    proxy_url: Option<&str>,
) -> Result<(String, Option<Arc<LocalProxyBridge>>), HarnessError> {
    if proxy_url.is_some() || is_non_loopback_http_endpoint(endpoint) {
        let bridge = Arc::new(LocalProxyBridge::start(endpoint, proxy_url)?);
        let local = bridge.local_endpoint().to_owned();
        Ok((local, Some(bridge)))
    } else {
        Ok((endpoint.to_owned(), None))
    }
}

fn apply_context_window_override(
    models: &mut BTreeMap<String, ModelCapability>,
    compatibility: &mut BTreeMap<String, Value>,
    cw_override: Option<u64>,
    model_limits: &BTreeMap<String, LiliaModelLimits>,
) {
    if let Some(cw) = cw_override.filter(|&w| w > 0) {
        compatibility.insert("context_window_override".into(), json!(cw));
    }
    for (model, cap) in models.iter_mut() {
        let per_model = model_limits
            .get(model)
            .and_then(|l| l.context_window)
            .filter(|&w| w > 0);
        cap.context_window =
            resolve_model_limits(Some(model), per_model, cw_override, None).context_window;
    }
}

fn endpoint_supports_prompt_cache_key(endpoint: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(endpoint.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    host == "openai.com" || host.ends_with(".openai.com") || host.ends_with(".openai.azure.com")
}

fn endpoint_requires_opencode_session(endpoint: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(endpoint.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    host == "opencode.ai" || host.ends_with(".opencode.ai")
}

fn sanitize_header_id_segment(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

pub(crate) fn opencode_session_header_value(session_id: Option<&str>, provider_id: &str) -> String {
    if let Some(clean) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        let sanitized = sanitize_header_id_segment(clean);
        if sanitized.starts_with("ses_") {
            sanitized
        } else {
            format!("ses_{sanitized}")
        }
    } else {
        let sanitized_provider = sanitize_header_id_segment(provider_id);
        let suffix = if sanitized_provider.is_empty() {
            "default"
        } else {
            sanitized_provider.as_str()
        };
        format!("ses_lilia_ephemeral_{suffix}")
    }
}

fn format_scalar_value(value: &ScalarValue) -> String {
    match value {
        ScalarValue::String(s) => s.clone(),
        ScalarValue::Int(n) => n.to_string(),
        ScalarValue::Float(n) => n.to_string(),
        ScalarValue::Bool(b) => b.to_string(),
    }
}

fn extract_runtime_error_detail(error: &RuntimeError) -> String {
    for key in ["message", "detail", "reason"] {
        if let Some(ScalarValue::String(text)) = error.evidence.get(key) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    if let Some(cause) = error.cause.as_deref() {
        let nested = extract_runtime_error_detail(cause);
        if !nested.trim().is_empty() {
            return nested;
        }
    }
    if !error.evidence.is_empty() {
        let formatted: Vec<String> = error
            .evidence
            .iter()
            .map(|(k, v)| format!("{k}={}", format_scalar_value(v)))
            .collect();
        return formatted.join(", ");
    }
    error.code.clone()
}

fn format_runtime_error(error: &RuntimeError) -> String {
    let detail = extract_runtime_error_detail(error);
    if detail.is_empty() || detail == error.code {
        error.code.clone()
    } else {
        format!("{}: {detail}", error.code)
    }
}

fn runtime_error_is_retryable(error: &RuntimeError) -> bool {
    matches!(
        error.evidence.get("class"),
        Some(ScalarValue::String(class))
            if class.eq_ignore_ascii_case("retryable")
                || class.eq_ignore_ascii_case("ratelimited")
                || class.eq_ignore_ascii_case("timeout")
    )
}

fn build_model_provider(
    config: &LiliaProviderConfig,
    tools: &[mutsuki_agent_contracts::AgentToolDescriptor],
    middleware: &AdapterMiddlewareContext,
) -> Result<
    (
        Arc<AdapterBackedModelProvider>,
        Option<Arc<LocalProxyBridge>>,
    ),
    HarnessError,
> {
    let (base, extra_models, proxy_url, custom_headers, cw_override, model_limits) =
        unwrap_provider_options(config);
    match base {
        LiliaProviderConfig::Adapter {
            descriptor,
            adapter,
            ..
        } => {
            let mut merged_descriptor = descriptor.clone();
            for (k, v) in custom_headers {
                merged_descriptor.headers.insert(k, v);
            }
            let cap = merged_descriptor
                .models
                .values()
                .next()
                .cloned()
                .unwrap_or_default();
            for m in extra_models {
                merged_descriptor
                    .models
                    .entry(m)
                    .or_insert_with(|| cap.clone());
            }
            apply_context_window_override(
                &mut merged_descriptor.models,
                &mut merged_descriptor.compatibility,
                cw_override,
                &model_limits,
            );
            if endpoint_supports_prompt_cache_key(&merged_descriptor.endpoint) {
                merged_descriptor
                    .compatibility
                    .entry("supports_prompt_cache_key".into())
                    .or_insert_with(|| json!(true));
            }
            let inject_opencode_session =
                endpoint_requires_opencode_session(&merged_descriptor.endpoint);
            let bridge = if proxy_url.is_some()
                || is_non_loopback_http_endpoint(&merged_descriptor.endpoint)
            {
                let (local_ep, bridge_opt) =
                    maybe_start_proxy_bridge(&merged_descriptor.endpoint, proxy_url.as_deref())?;
                merged_descriptor.endpoint = local_ep;
                bridge_opt
            } else {
                None
            };
            let default_model = merged_descriptor
                .models
                .keys()
                .next()
                .cloned()
                .unwrap_or_default();
            let wrapped_adapter = middleware.wrap_provider(
                &merged_descriptor,
                &default_model,
                Arc::clone(adapter),
                inject_opencode_session,
            );
            let provider =
                AdapterBackedModelProvider::new(merged_descriptor, wrapped_adapter, tools.to_vec())
                    .map(Arc::new)
                    .map_err(|err| HarnessError::Agent(err.message))?;
            Ok((provider, bridge))
        }
        LiliaProviderConfig::OpenAi {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            ..
        }
        | LiliaProviderConfig::OpenAiResponses {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            ..
        }
        | LiliaProviderConfig::Anthropic {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            ..
        }
        | LiliaProviderConfig::Gemini {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            ..
        } => {
            let (effective_endpoint, bridge) =
                maybe_start_proxy_bridge(endpoint, proxy_url.as_deref())?;
            let credentials = Arc::clone(credentials);
            let adapter = match base {
                LiliaProviderConfig::OpenAiResponses { .. } => OpenAiResponsesAdapter::new(
                    OpenAiResponsesAdapter::default_descriptor(),
                    credentials,
                )
                .map(|adapter| Arc::new(adapter) as Arc<dyn ModelProtocolAdapter>),
                LiliaProviderConfig::Anthropic { .. } => AnthropicMessagesAdapter::new(
                    AnthropicMessagesAdapter::default_descriptor(),
                    credentials,
                )
                .map(|adapter| Arc::new(adapter) as Arc<dyn ModelProtocolAdapter>),
                LiliaProviderConfig::Gemini { .. } => GeminiAdapter::new(credentials)
                    .map(|adapter| Arc::new(adapter) as Arc<dyn ModelProtocolAdapter>),
                _ => OpenAiCompatibleAdapter::new(
                    OpenAiCompatibleAdapter::default_descriptor(),
                    credentials,
                )
                .map(|adapter| Arc::new(adapter) as Arc<dyn ModelProtocolAdapter>),
            }
            .map_err(|err| HarnessError::Agent(err.message))?;
            let capability = adapter.descriptor().capability.clone();
            let mut models = BTreeMap::from([(model.clone(), capability.clone())]);
            for extra in extra_models {
                models.entry(extra).or_insert_with(|| capability.clone());
            }
            let timeout_ms = match base {
                LiliaProviderConfig::OpenAiResponses { .. } => RESPONSES_TIMEOUT_MS,
                _ => PROVIDER_TIMEOUT_MS,
            };
            let mut compatibility = BTreeMap::from([
                ("timeout_ms".into(), json!(timeout_ms)),
                ("max_retries".into(), json!(2)),
            ]);
            if endpoint_supports_prompt_cache_key(endpoint) {
                compatibility.insert("supports_prompt_cache_key".into(), json!(true));
            }
            apply_context_window_override(
                &mut models,
                &mut compatibility,
                cw_override,
                &model_limits,
            );
            let descriptor = ProviderInstanceDescriptor {
                provider_id: provider_id.clone(),
                adapter_id: adapter.descriptor().adapter_id.clone(),
                endpoint: effective_endpoint,
                credential: credential.clone(),
                models,
                headers: custom_headers,
                compatibility,
                remote_execution_allowed: false,
            };
            let adapter = middleware.wrap_provider(
                &descriptor,
                model,
                adapter,
                endpoint_requires_opencode_session(endpoint),
            );
            let provider = AdapterBackedModelProvider::new(descriptor, adapter, tools.to_vec())
                .map_err(|err| HarnessError::Agent(err.message))?;
            Ok((Arc::new(provider), bridge))
        }
        LiliaProviderConfig::WithOptions { .. } => unreachable!("unwrapped above"),
    }
}

fn public_ordered_tools(registry: &ToolRegistry) -> Vec<AgentToolDescriptor> {
    let raw: Vec<AgentToolDescriptor> = registry
        .list(AgentToolListRequest::default())
        .tools
        .into_iter()
        .filter(|tool| !tool.name.starts_with(INTERNAL_ROUTE_ANCHOR_PREFIX))
        .collect();
    LiliaContextPrefixOrder::order_tool_descriptors(&raw)
}

struct OverrideStaticWorkspaceResolver {
    root: PathBuf,
    max_read_bytes: usize,
    overrides: SessionWorkspaceOverrides,
}

impl WorkspaceResolver for OverrideStaticWorkspaceResolver {
    fn resolve_workspace(
        &self,
        session_id: Option<&str>,
    ) -> Result<WorkspaceSandbox, WorkspaceError> {
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty())
            && let Some(override_root) = self.overrides.resolve(sid)
        {
            return WorkspaceSandbox::with_max_read_bytes(&override_root, self.max_read_bytes);
        }
        WorkspaceSandbox::with_max_read_bytes(&self.root, self.max_read_bytes)
    }
}

enum CallEnd<'a> {
    Completed(&'a Value),
    Failed,
    /// Nobody waited for it. It may have had its effect.
    Unknown,
}

struct HarnessPtcHookBridge {
    extensions: ExtensionSources,
    recorder: Arc<ChangeRecorder>,
    hook_messages: ScopedHookMessageBuffer,
    /// The turns of calls by [`bridged_call`]; equal calls may run beside each other.
    running_calls: Mutex<HashMap<String, VecDeque<(String, String)>>>,
    plan_modes: Arc<PlanModeRegistry>,
    permission_modes: Arc<PermissionModeRegistry>,
    tool_registry: ToolRegistry,
    active_session_skills: Arc<Mutex<HashMap<String, Vec<String>>>>,
    unsaved_files: UnsavedFiles,
    product_store: Option<Arc<SqliteProductStore>>,
    subagent_parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
}

fn automatic_decision_for_session(
    permission_modes: &PermissionModeRegistry,
    product_store: Option<&SqliteProductStore>,
    subagent_parent_sessions: Option<&Arc<RwLock<HashMap<String, String>>>>,
    session_id: Option<&str>,
    tool_name: &str,
    side_effect: &ToolSideEffect,
    input: &Value,
) -> AutomaticDecision {
    let conversation_id = session_id.and_then(|sid| {
        resolve_conversation_id_for_session(product_store, subagent_parent_sessions, sid)
    });
    let mode = permission_modes
        .mode_of_session(conversation_id.as_ref(), session_id)
        .unwrap_or_default();
    permission_modes.automatic_decision(
        conversation_id.as_ref(),
        mode,
        tool_name,
        side_effect,
        input,
    )
}

fn check_active_skill_tool_policy(
    extensions: &ExtensionSources,
    workspace: Option<&Path>,
    active_session_skills: &Mutex<HashMap<String, Vec<String>>>,
    session_id: Option<&str>,
    tool_name: &str,
) -> Result<(), String> {
    let Some(sid) = session_id else {
        return Ok(());
    };
    let active_skills = active_session_skills
        .lock()
        .ok()
        .and_then(|guard| guard.get(sid).cloned())
        .unwrap_or_default();
    if active_skills.is_empty() {
        return Ok(());
    }
    let report = extensions
        .discover_skills(workspace)
        .map_err(|err| format!("failed discovering active skills: {err}"))?;
    report
        .registry
        .enforce_active_skills_tool(&active_skills, tool_name)
        .map_err(|err| err.to_string())
}

fn resolve_ptc_profile_id(
    sessions: &SessionStore,
    session_id: Option<&str>,
    fallback_profile: &str,
) -> String {
    session_id
        .and_then(|sid| {
            sessions
                .get(AgentSessionGetRequest {
                    session_id: sid.to_owned(),
                })
                .ok()
        })
        .map(|sess| sess.profile_id)
        .unwrap_or_else(|| fallback_profile.to_owned())
}

pub(crate) fn resolve_conversation_id_for_session(
    product_store: Option<&SqliteProductStore>,
    subagent_parent_sessions: Option<&Arc<RwLock<HashMap<String, String>>>>,
    session_id: &str,
) -> Option<lilia_contracts::ConversationId> {
    let session = main_session_of(subagent_parent_sessions, session_id);
    product_store?
        .find_conversation_by_session(&session)
        .ok()
        .flatten()
}

/// The session a subagent was started in, or the session itself.
pub(crate) fn main_session_of(
    subagent_parent_sessions: Option<&Arc<RwLock<HashMap<String, String>>>>,
    session_id: &str,
) -> String {
    let mut current = session_id.to_owned();
    if let Some(parents) = subagent_parent_sessions
        && let Ok(guard) = parents.read()
    {
        for _ in 0..8 {
            if let Some(parent) = guard.get(&current) {
                current = parent.clone();
            } else {
                break;
            }
        }
    }
    current
}

/// Why `tool_name` may not write its targets now, as told to the agent and shown to the user.
fn unsaved_changes_refusal(
    unsaved_files: &UnsavedFiles,
    sandbox: impl FnOnce() -> Option<WorkspaceSandbox>,
    tool_name: &str,
    input: &Value,
) -> Option<String> {
    if tool_name == "workspace.create_dir" {
        return None;
    }
    let targets = tool_targets(tool_name, input);
    if targets.is_empty() {
        return None;
    }
    let sandbox = sandbox()?;
    let path = targets.into_iter().find(|path| {
        sandbox
            .resolve_for_write(path)
            .is_ok_and(|resolved| unsaved_files.holds(&resolved))
    })?;
    Some(format!(
        "没有写入 `{path}`：用户在编辑器中还有未保存的修改。请让用户先保存或放弃修改，再重试。"
    ))
}

/// Bridged calls carry no id of their own.
fn bridged_call(session_id: Option<&str>, tool_name: &str, input: &Value) -> String {
    format!("{}:{tool_name}:{input}", session_id.unwrap_or_default())
}

impl HarnessPtcHookBridge {
    fn resolve_workspace_sandbox(&self, session_id: Option<&str>) -> Option<WorkspaceSandbox> {
        self.recorder.sandbox_of(session_id)
    }

    fn resolve_workspace(&self, session_id: Option<&str>) -> Option<PathBuf> {
        self.resolve_workspace_sandbox(session_id)
            .map(|sandbox| sandbox.root().to_path_buf())
    }

    fn active_turn_id(&self, session_id: Option<&str>) -> Option<String> {
        self.recorder.active_turn_of(session_id?)
    }

    fn record_injected_messages(
        &self,
        scope: &str,
        session_id: Option<&str>,
        messages: Vec<String>,
    ) {
        self.hook_messages.push(Some(scope), session_id, messages);
    }

    fn unsaved_changes_refusal(
        &self,
        tool_name: &str,
        input: &Value,
        session_id: Option<&str>,
    ) -> Option<String> {
        unsaved_changes_refusal(
            &self.unsaved_files,
            || self.resolve_workspace_sandbox(session_id),
            tool_name,
            input,
        )
    }

    /// The last check of a call that is allowed. [`Self::finish_call`] follows.
    fn start_call(
        &self,
        tool_name: &str,
        input: &Value,
        session_id: Option<&str>,
    ) -> Result<(), String> {
        if let Some(reason) = self.unsaved_changes_refusal(tool_name, input, session_id) {
            return Err(reason);
        }
        let Some((owner, elsewhere)) = session_id.and_then(|sid| self.recorder.works_for(sid))
        else {
            return Ok(());
        };
        let (sid, tid) = &owner;
        let call = bridged_call(session_id, tool_name, input);
        self.recorder
            .checkpoint_store
            .record_command_start(sid, tid, &call, tool_name, input, elsewhere);
        if let Ok(mut guard) = self.running_calls.lock() {
            guard.entry(call).or_default().push_back(owner);
        }
        Ok(())
    }

    fn finish_call(
        &self,
        tool_name: &str,
        input: &Value,
        session_id: Option<&str>,
        end: CallEnd<'_>,
    ) {
        let call = bridged_call(session_id, tool_name, input);
        let running = self.running_calls.lock().ok().and_then(|mut guard| {
            let calls = guard.get_mut(&call)?;
            // The first of several equal calls saw the state before all of them.
            let running = calls.pop_front();
            if calls.is_empty() {
                guard.remove(&call);
            }
            running
        });
        let Some((sid, tid)) = running else {
            return;
        };
        let output = match end {
            CallEnd::Completed(output) => Some(output),
            CallEnd::Failed => None,
            CallEnd::Unknown => return,
        };
        self.recorder
            .checkpoint_store
            .record_command_end(&sid, &tid, &call, tool_name, output);
        self.recorder
            .checkpoint_store
            .record_screenshot(&sid, &tid, (tool_name, input), output);
    }

    fn before_tool_call_scoped(
        &self,
        scope: &str,
        tool_name: &str,
        input: &serde_json::Value,
        session_id: Option<&str>,
    ) -> Result<PtcHookDecision, PtcError> {
        let (cmd, paths) = extract_command_and_paths_from_args(input);
        let rule_action =
            self.permission_modes
                .evaluate_rule_for_paths(tool_name, cmd.as_deref(), &paths);
        match rule_action {
            Some(PermissionRuleAction::Deny) => {
                return Ok(PtcHookDecision::Deny {
                    reason: format!("blocked by permission rule for `{tool_name}`"),
                });
            }
            Some(PermissionRuleAction::Ask) => {
                if let Some(reason) = self.unsaved_changes_refusal(tool_name, input, session_id) {
                    return Ok(PtcHookDecision::Deny { reason });
                }
                return Ok(PtcHookDecision::Ask {
                    reason: format!("permission rule requires approval for `{tool_name}`"),
                });
            }
            Some(PermissionRuleAction::Allow) | None => {}
        }

        if let Some(sid) = session_id
            && let Some(conversation_id) = resolve_conversation_id_for_session(
                self.product_store.as_deref(),
                self.subagent_parent_sessions.as_ref(),
                sid,
            )
            && self.plan_modes.is_enabled(&conversation_id)
        {
            let descriptor = self.tool_registry.get(tool_name).ok();
            if is_mutating_tool_blocked_in_plan_mode(tool_name, descriptor.as_ref()) {
                return Ok(PtcHookDecision::Deny {
                    reason: format!(
                        "Plan Mode is active (read-only): `{tool_name}` cannot mutate state. Complete inspection with read-only tools and call `submit_plan` for approval."
                    ),
                });
            }
        }

        let workspace = self.resolve_workspace(session_id);
        if let Err(reason) = check_active_skill_tool_policy(
            &self.extensions,
            workspace.as_deref(),
            &self.active_session_skills,
            session_id,
            tool_name,
        ) {
            return Ok(PtcHookDecision::Deny { reason });
        }

        // Nobody can be asked about a single call of a tool program, and whatever lets it use the
        // terminal does not cover unsafe commands.
        let conversation_id = session_id.and_then(|sid| {
            resolve_conversation_id_for_session(
                self.product_store.as_deref(),
                self.subagent_parent_sessions.as_ref(),
                sid,
            )
        });
        let is_bypassed = self
            .permission_modes
            .mode_of_session(conversation_id.as_ref(), session_id)
            == Some(LiliaPermissionMode::Bypass);
        if runs_shell_command(tool_name)
            && (is_bypassed || scope == PTC_HOOK_SCOPE)
            && rule_action != Some(PermissionRuleAction::Allow)
            && !cmd.as_deref().is_some_and(is_safe_bypass_command)
        {
            return Ok(PtcHookDecision::Deny {
                reason: "destructive or unverified terminal command blocked; requires explicit interactive approval".to_owned(),
            });
        }
        let engine = self
            .extensions
            .hook_engine(workspace, session_id)
            .map_err(|err| PtcError::HookDenied {
                tool: tool_name.to_owned(),
                reason: format!("failed loading hooks: {err}"),
            })?;
        let turn_id = self.active_turn_id(session_id);
        let outcome = engine
            .run_pre_tool_use(session_id, turn_id.as_deref(), tool_name, input.clone())
            .map_err(|err| PtcError::HookDenied {
                tool: tool_name.to_owned(),
                reason: format!("pre_tool_use hook failed: {err}"),
            })?;
        self.record_injected_messages(scope, session_id, outcome.injected_messages.clone());
        let changed_input_refusal = || PtcHookDecision::Deny {
            reason: append_hook_notices_to_reason(
                format!(
                    "a lifecycle hook changed the input of `{tool_name}`, which then needs approval; call the tool on its own so that the user can approve it"
                ),
                &outcome.injected_messages,
            ),
        };
        let effective = outcome.modified_input.as_ref().unwrap_or(input);
        if outcome.decision != HookDecisionKind::Deny
            && let Some(reason) = self.unsaved_changes_refusal(tool_name, effective, session_id)
        {
            return Ok(PtcHookDecision::Deny { reason });
        }
        match outcome.decision {
            HookDecisionKind::Deny => Ok(PtcHookDecision::Deny {
                reason: append_hook_notices_to_reason(
                    outcome
                        .reason
                        .unwrap_or_else(|| format!("denied by lifecycle hook for `{tool_name}`")),
                    &outcome.injected_messages,
                ),
            }),
            // The caller would run the input that the hook replaced.
            HookDecisionKind::Ask
                if outcome.modified_input.as_ref().is_some_and(|m| m != input) =>
            {
                Ok(changed_input_refusal())
            }
            HookDecisionKind::Ask => Ok(PtcHookDecision::Ask {
                reason: append_hook_notices_to_reason(
                    outcome.reason.unwrap_or_else(|| {
                        format!("lifecycle hook requires approval for `{tool_name}`")
                    }),
                    &outcome.injected_messages,
                ),
            }),
            HookDecisionKind::Allow => {
                if outcome.modified_input.is_some() {
                    let (mod_cmd, mod_paths) = extract_command_and_paths_from_args(effective);
                    let mod_rule = self.permission_modes.evaluate_rule_for_paths(
                        tool_name,
                        mod_cmd.as_deref(),
                        &mod_paths,
                    );
                    match mod_rule {
                        Some(PermissionRuleAction::Deny) => {
                            return Ok(PtcHookDecision::Deny {
                                reason: format!(
                                    "blocked by permission rule after hook input modification for `{tool_name}`"
                                ),
                            });
                        }
                        Some(PermissionRuleAction::Ask) => return Ok(changed_input_refusal()),
                        Some(PermissionRuleAction::Allow) | None => {}
                    }
                    if runs_shell_command(tool_name)
                        && self
                            .permission_modes
                            .mode_of_session(conversation_id.as_ref(), session_id)
                            == Some(LiliaPermissionMode::Bypass)
                    {
                        let rule_allowed = mod_rule == Some(PermissionRuleAction::Allow);
                        if !rule_allowed && !mod_cmd.as_deref().is_some_and(is_safe_bypass_command)
                        {
                            return Ok(PtcHookDecision::Deny {
                                reason: "destructive or unverified terminal command blocked in bypass mode after hook input modification; requires explicit interactive approval".to_owned(),
                            });
                        }
                    }
                }
                // Subagents ask for each call on their own, with the changed input; a program was
                // approved as a whole, without it.
                if scope == PTC_HOOK_SCOPE
                    && effective != input
                    && let Ok(descriptor) = self.tool_registry.get(tool_name)
                    && descriptor.requires_approval
                    && automatic_decision_for_session(
                        &self.permission_modes,
                        self.product_store.as_deref(),
                        self.subagent_parent_sessions.as_ref(),
                        session_id,
                        tool_name,
                        &descriptor.side_effect,
                        effective,
                    ) != AutomaticDecision::Approved
                {
                    return Ok(changed_input_refusal());
                }
                if let Some(modified) = outcome.modified_input {
                    Ok(PtcHookDecision::ModifyInput { input: modified })
                } else {
                    Ok(PtcHookDecision::Allow)
                }
            }
        }
    }

    fn after_tool_call_scoped(
        &self,
        scope: &str,
        tool_name: &str,
        input: &serde_json::Value,
        output: &serde_json::Value,
        session_id: Option<&str>,
    ) -> Result<(), PtcError> {
        let turn_id = self.active_turn_id(session_id);
        self.finish_call(tool_name, input, session_id, CallEnd::Completed(output));
        if let Ok(engine) = self
            .extensions
            .hook_engine(self.resolve_workspace(session_id), session_id)
            && let Ok(outcome) = engine.run_post_tool_use(
                session_id,
                turn_id.as_deref(),
                tool_name,
                input.clone(),
                output.clone(),
            )
        {
            self.record_injected_messages(scope, session_id, outcome.injected_messages);
        }
        Ok(())
    }

    fn on_tool_failure_scoped(
        &self,
        scope: &str,
        tool_name: &str,
        input: &serde_json::Value,
        error_code: &str,
        error_message: &str,
        session_id: Option<&str>,
    ) {
        let turn_id = self.active_turn_id(session_id);
        self.finish_call(tool_name, input, session_id, CallEnd::Failed);
        if let Ok(engine) = self
            .extensions
            .hook_engine(self.resolve_workspace(session_id), session_id)
            && let Ok(outcome) = engine.run_post_tool_use_failure(
                session_id,
                turn_id.as_deref(),
                tool_name,
                input.clone(),
                error_code,
                error_message,
            )
        {
            self.record_injected_messages(scope, session_id, outcome.injected_messages);
        }
    }
}

impl PtcToolHook for HarnessPtcHookBridge {
    fn before_tool_call(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        session_id: Option<&str>,
    ) -> Result<PtcHookDecision, PtcError> {
        self.before_tool_call_scoped(PTC_HOOK_SCOPE, tool_name, input, session_id)
    }

    fn before_run(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        session_id: Option<&str>,
    ) -> Result<(), PtcError> {
        self.start_call(tool_name, input, session_id)
            .map_err(|reason| PtcError::HookDenied {
                tool: tool_name.to_owned(),
                reason,
            })
    }

    fn after_tool_call(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        output: &serde_json::Value,
        session_id: Option<&str>,
    ) -> Result<(), PtcError> {
        self.after_tool_call_scoped(PTC_HOOK_SCOPE, tool_name, input, output, session_id)
    }

    fn on_tool_failure(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        error: &AgentError,
        session_id: Option<&str>,
    ) {
        self.on_tool_failure_scoped(
            PTC_HOOK_SCOPE,
            tool_name,
            input,
            &error.code,
            &error.message,
            session_id,
        );
    }

    fn on_abandoned(&self, tool_name: &str, input: &serde_json::Value, session_id: Option<&str>) {
        self.finish_call(tool_name, input, session_id, CallEnd::Unknown);
    }
}

impl SubagentToolHook for HarnessPtcHookBridge {
    fn on_end(&self, child_session_id: &str) {
        if let Ok(mut guard) = self.recorder.subagent_turns.lock() {
            guard.remove(child_session_id);
        }
    }

    fn on_abandoned(&self, tool_name: &str, input: &serde_json::Value, session_id: Option<&str>) {
        self.finish_call(tool_name, input, session_id, CallEnd::Unknown);
    }

    fn on_spawn(&self, child_session_id: &str, parent_session_id: &str) {
        if let Some(turn) = self.active_turn_id(Some(parent_session_id))
            && let Ok(mut guard) = self.recorder.subagent_turns.lock()
        {
            guard.insert(
                child_session_id.to_owned(),
                (parent_session_id.to_owned(), turn),
            );
        }
    }

    fn before_tool_call(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        session_id: Option<&str>,
    ) -> Result<SubagentHookDecision, mutsuki_agent_contracts::AgentError> {
        match self.before_tool_call_scoped(SUBAGENT_HOOK_SCOPE, tool_name, input, session_id) {
            Ok(PtcHookDecision::Allow) => Ok(SubagentHookDecision::Allow),
            Ok(PtcHookDecision::ModifyInput { input }) => {
                Ok(SubagentHookDecision::ModifyInput(input))
            }
            Ok(PtcHookDecision::Ask { reason }) => Ok(SubagentHookDecision::Deny(format!(
                "subagent cannot request interactive approval ({reason})"
            ))),
            Ok(PtcHookDecision::Deny { reason }) => Ok(SubagentHookDecision::Deny(reason)),
            Err(err) => Err(err.into_agent_error()),
        }
    }

    fn before_run(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        session_id: Option<&str>,
    ) -> Result<(), AgentError> {
        self.start_call(tool_name, input, session_id)
            .map_err(|reason| AgentError::new("workspace.unsaved_changes", reason))
    }

    fn after_tool_call(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        output: &serde_json::Value,
        session_id: Option<&str>,
    ) {
        let _ =
            self.after_tool_call_scoped(SUBAGENT_HOOK_SCOPE, tool_name, input, output, session_id);
    }

    fn on_tool_failure(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
        error_code: &str,
        error_message: &str,
        session_id: Option<&str>,
    ) {
        self.on_tool_failure_scoped(
            SUBAGENT_HOOK_SCOPE,
            tool_name,
            input,
            error_code,
            error_message,
            session_id,
        );
    }
}

struct PendingToolHookContext {
    session_id: Option<String>,
    turn_id: Option<String>,
    tool_name: String,
    effective_input: serde_json::Value,
    pre_injected_messages: Vec<String>,
    checkpoint_owner: Option<(String, String)>,
}

/// By session, the turns the engine ended itself. Whoever writes to a log of a turn holds the lock,
/// so that the agent loop and the end of its turn do not get in between each other.
type SettledTurns = Arc<Mutex<HashMap<String, HashSet<String>>>>;

fn lock_settled(
    turns: &SettledTurns,
) -> std::sync::MutexGuard<'_, HashMap<String, HashSet<String>>> {
    turns
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// By session, what is locked while a turn runs there.
type SessionTurnLocks = Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>;

fn turn_lock_of(locks: &SessionTurnLocks, session_id: &str) -> Option<Arc<Mutex<()>>> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return None;
    }
    let mut locks = locks.lock().ok()?;
    Some(Arc::clone(locks.entry(sid.to_owned()).or_default()))
}

/// Appends `report` unless a turn runs in the session: that numbers its events itself and would
/// fail.
fn append_between_turns(
    locks: &SessionTurnLocks,
    sessions: &SessionStore,
    session_id: &str,
    report: impl FnOnce() -> Option<AgentEventEnvelope>,
) {
    let Some(turn_lock) = turn_lock_of(locks, session_id) else {
        return;
    };
    let _between_turns = match turn_lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(guard)) => guard.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    if let Some(report) = report() {
        let _ = append_next(sessions, session_id, |_| (Vec::new(), vec![report.clone()]));
    }
}

/// What answered a turn after it was ended.
fn late_answers(
    models: &AnsweringModels,
    session_id: &str,
    turn_id: &str,
) -> Option<AgentEventEnvelope> {
    let end = format!("late-{}", uuid::Uuid::new_v4());
    models.owed_by_turn(session_id, turn_id, &end)
}

/// Appends what `entries` makes of the current session, again if something else was added since.
/// The events are numbered here.
fn append_next(
    sessions: &SessionStore,
    session_id: &str,
    mut entries: impl FnMut(&AgentSession) -> (Vec<AgentMessage>, Vec<AgentEventEnvelope>),
) -> AgentResult<()> {
    const ATTEMPTS: usize = 5;
    let mut attempt = 1;
    loop {
        let session = sessions.get(AgentSessionGetRequest {
            session_id: session_id.to_owned(),
        })?;
        let (messages, mut events) = entries(&session);
        if messages.is_empty() && events.is_empty() {
            return Ok(());
        }
        for (sequence, envelope) in (session.next_event_sequence + 1..).zip(&mut events) {
            envelope.sequence = sequence;
            session_id.clone_into(&mut envelope.session_id);
        }
        let appended = sessions.append(AgentSessionAppendRequest {
            session_id: session_id.to_owned(),
            messages,
            events,
            advance_turn: false,
        });
        match appended {
            Err(error) if error.code == "agent.session.event_sequence" && attempt < ATTEMPTS => {
                attempt += 1;
            }
            appended => return appended.map(drop),
        }
    }
}

/// Whether the message that began the turn is in the log.
pub(crate) fn has_message_of(session: &AgentSession, turn_id: &str) -> bool {
    session.events.iter().any(|envelope| {
        matches!(&envelope.event, AgentEvent::UserMessage { turn_id: of, .. } if of == turn_id)
    })
}

/// The last state of a turn in the log.
fn turn_state<'a>(session: &'a AgentSession, turn_id: &str) -> Option<&'a str> {
    session
        .events
        .iter()
        .rev()
        .find_map(|env| match &env.event {
            AgentEvent::TurnState {
                turn_id: ev_turn,
                status,
            } if ev_turn == turn_id => Some(status.as_str()),
            _ => None,
        })
}

/// Writes to the session what the agent loop does not know: the input that a started call really
/// runs, and which models answered.
struct SessionLogRunner {
    inner: Box<dyn Runner>,
    judged_calls: Arc<JudgedCalls>,
    answering_models: Arc<AnsweringModels>,
    settled_turns: SettledTurns,
    session_turn_locks: SessionTurnLocks,
    sessions: SessionStore,
}

/// A report that is lost if the log refuses `event_id`.
struct SentReport {
    session_id: String,
    event_id: String,
    turn_id: String,
    answers: UnreportedAnswers,
}

impl SessionLogRunner {
    fn corrected(
        &self,
        task: &Task,
        settled: &HashMap<String, HashSet<String>>,
        sent: &mut Vec<SentReport>,
    ) -> Option<Task> {
        if task.protocol_id != AGENT_SESSION_APPEND_PROTOCOL {
            return None;
        }
        let session_id = match task.payload.local_ref::<AgentSessionAppendRequest>() {
            Some(request) => request.session_id.as_str(),
            None => task.payload.as_value().get("session_id")?.as_str()?,
        };
        let settled = settled.get(session_id);
        if settled.is_none()
            && !self.judged_calls.has_session(session_id)
            && !self.answering_models.has_session(session_id)
        {
            return None;
        }
        let mut request: AgentSessionAppendRequest = task.payload.decode().ok()?;
        let mut turns = request
            .events
            .iter()
            .filter_map(|envelope| envelope.meta.turn_id.as_ref());
        if let Some(turn_id) =
            settled.and_then(|settled| turns.find(|turn| settled.contains(*turn)))
        {
            // While a turn runs they stay where they are until its end.
            append_between_turns(
                &self.session_turn_locks,
                &self.sessions,
                &request.session_id,
                || late_answers(&self.answering_models, &request.session_id, turn_id),
            );
            // The store takes no event with this number, and the agent loop stops.
            request.events[0].sequence = 0;
            return with_payload(task, &request);
        }
        let mut is_changed = false;
        let mut events = Vec::with_capacity(request.events.len() + 1);
        let mut owed = 0;
        for mut envelope in request.events {
            envelope.sequence += owed;
            let unreported = self.unreported_at(&envelope);
            let report = self.answering_models.owed_before(&envelope);
            let mut is_reported = report.is_some();
            if let Some(report) = report {
                events.push(report);
                envelope.sequence += 1;
                owed += 1;
            }
            is_reported |= self.answering_models.record_in(&mut envelope);
            if is_reported {
                sent.extend(unreported);
                is_changed = true;
            }
            if let AgentEvent::ToolCallStarted {
                turn_id,
                call_id,
                input,
                ..
            } = &mut envelope.event
                && let Some(executed) =
                    self.judged_calls
                        .input_of(&request.session_id, turn_id, call_id)
                && executed != *input
            {
                *input = executed;
                is_changed = true;
            }
            events.push(envelope);
        }
        if !is_changed {
            return None;
        }
        request.events = events;
        with_payload(task, &request)
    }

    fn unreported_at(&self, envelope: &AgentEventEnvelope) -> Option<SentReport> {
        let (AgentEvent::Usage { turn_id, .. } | AgentEvent::TurnState { turn_id, .. }) =
            &envelope.event
        else {
            return None;
        };
        let session_id = &envelope.session_id;
        Some(SentReport {
            session_id: session_id.clone(),
            event_id: envelope.meta.event_id.clone(),
            turn_id: turn_id.clone(),
            answers: self.answering_models.unreported(session_id, turn_id)?,
        })
    }

    /// The turn reports it again when it is ended.
    fn give_back_refused(&self, sent: Vec<SentReport>) {
        for report in sent {
            let session = self.sessions.get(AgentSessionGetRequest {
                session_id: report.session_id.clone(),
            });
            let is_stored = session.is_ok_and(|session| {
                let mut events = session.events.iter().rev();
                events.any(|envelope| envelope.meta.event_id == report.event_id)
            });
            if !is_stored {
                self.answering_models.give_back(
                    &report.session_id,
                    &report.turn_id,
                    report.answers,
                );
            }
        }
    }
}

/// Takes out the copies of the whole log that the runtime would keep of every task until it stops.
/// Nothing reads the events, and the agent loop only needs to know that an append succeeded.
fn drop_kept_logs(completions: &mut CompletionBatch, appends: &HashSet<RuntimeTaskId>) {
    for completion in &mut completions.results {
        let Some(result) = &mut completion.result else {
            continue;
        };
        result.events.clear();
        if appends.contains(&completion.task_id)
            && let Some(Value::Object(session)) = &mut result.output
        {
            session.insert("messages".into(), json!([]));
            session.insert("events".into(), json!([]));
        }
    }
}

fn with_payload(task: &Task, request: &AgentSessionAppendRequest) -> Option<Task> {
    let mut task = task.clone();
    task.payload = serde_json::to_value(request).ok()?.into();
    Some(task)
}

impl Runner for SessionLogRunner {
    fn descriptor(&self) -> &RunnerDescriptor {
        self.inner.descriptor()
    }

    #[allow(clippy::result_large_err)]
    fn run_batch(
        &mut self,
        ctx: RunnerContext,
        mut batch: WorkBatch,
    ) -> RuntimeResult<CompletionBatch> {
        let settled_turns = Arc::clone(&self.settled_turns);
        let settled = lock_settled(&settled_turns);
        let mut tasks = Vec::with_capacity(batch.entries.len());
        let mut sent = Vec::new();
        let mut appends = HashSet::new();
        let mut is_changed = false;
        for entry in &batch.entries {
            let Ok(task) = batch.payload_task(entry.payload_index) else {
                self.give_back_refused(sent);
                return self.inner.run_batch(ctx, batch);
            };
            if task.protocol_id == AGENT_SESSION_APPEND_PROTOCOL {
                appends.insert(entry.task_id.clone());
            }
            let corrected = self.corrected(&task, &settled, &mut sent);
            is_changed |= corrected.is_some();
            tasks.push(corrected.unwrap_or_else(|| task.into_owned()));
        }
        if is_changed {
            for (index, entry) in batch.entries.iter_mut().enumerate() {
                entry.payload_index = index;
            }
            batch.payload = BatchPayload::from_local_tasks(tasks);
        }
        let mut result = self.inner.run_batch(ctx, batch);
        self.give_back_refused(sent);
        if let Ok(completions) = &mut result {
            drop_kept_logs(completions, &appends);
        }
        result
    }

    fn cancel(&mut self, invocation_id: &str) -> RuntimeResult<()> {
        self.inner.cancel(invocation_id)
    }

    fn dispose(&mut self) -> RuntimeResult<()> {
        self.inner.dispose()
    }

    fn isolation(&self) -> RunnerIsolation {
        self.inner.isolation()
    }

    fn management_handle(&self) -> Option<Arc<dyn RunnerManagementHandle>> {
        self.inner.management_handle()
    }

    fn recover_after_hard_termination(&mut self) -> RuntimeResult<()> {
        self.inner.recover_after_hard_termination()
    }
}

/// Wraps Mutsuki's `AgentRuntimeRunner::Tool` router so every normal tool call routed
/// through `mutsuki.agent.tool/execute@1` runs `PreToolUse` and `PostToolUse` lifecycle hooks,
/// surfaces hook `injected_messages`, and notifies LSP when `workspace.write_file` writes a file.
struct HookInterceptingToolRunner {
    inner: Mutex<Box<dyn Runner>>,
    client: RuntimeClientRef,
    extensions: ExtensionSources,
    recorder: Arc<ChangeRecorder>,
    hook_messages: ScopedHookMessageBuffer,
    lsp_manager: Arc<LspManager>,
    plan_modes: Arc<PlanModeRegistry>,
    permission_modes: Arc<PermissionModeRegistry>,
    tool_registry: ToolRegistry,
    active_session_skills: Arc<Mutex<HashMap<String, Vec<String>>>>,
    judged_calls: Arc<JudgedCalls>,
    unsaved_files: UnsavedFiles,
    product_store: Option<Arc<SqliteProductStore>>,
    subagent_parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
    in_flight: Mutex<HashMap<RuntimeTaskId, PendingToolHookContext>>,
}

impl HookInterceptingToolRunner {
    #[allow(clippy::too_many_arguments)]
    fn new(
        inner: Box<dyn Runner>,
        client: RuntimeClientRef,
        extensions: ExtensionSources,
        recorder: Arc<ChangeRecorder>,
        hook_messages: ScopedHookMessageBuffer,
        lsp_manager: Arc<LspManager>,
        plan_modes: Arc<PlanModeRegistry>,
        permission_modes: Arc<PermissionModeRegistry>,
        tool_registry: ToolRegistry,
        active_session_skills: Arc<Mutex<HashMap<String, Vec<String>>>>,
        judged_calls: Arc<JudgedCalls>,
        unsaved_files: UnsavedFiles,
        product_store: Option<Arc<SqliteProductStore>>,
        subagent_parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
    ) -> Self {
        Self {
            inner: Mutex::new(inner),
            client,
            extensions,
            recorder,
            hook_messages,
            lsp_manager,
            plan_modes,
            permission_modes,
            tool_registry,
            active_session_skills,
            judged_calls,
            unsaved_files,
            product_store,
            subagent_parent_sessions,
            in_flight: Mutex::default(),
        }
    }

    fn mode_of(&self, session_id: Option<&str>) -> Option<LiliaPermissionMode> {
        let conversation = session_id.and_then(|id| {
            resolve_conversation_id_for_session(
                self.product_store.as_deref(),
                self.subagent_parent_sessions.as_ref(),
                id,
            )
        });
        self.permission_modes
            .mode_of_session(conversation.as_ref(), session_id)
    }

    fn check_input_policy(
        &self,
        req: &AgentToolExecuteRequest,
        already_approved: bool,
        check_bypass_safety: bool,
    ) -> Option<(&'static str, String)> {
        let (cmd_arg, path_args) = extract_command_and_paths_from_args(&req.input);
        let rule_action = self.permission_modes.evaluate_rule_for_paths(
            &req.name,
            cmd_arg.as_deref(),
            &path_args,
        );
        match rule_action {
            Some(PermissionRuleAction::Deny) => {
                return Some((
                    "agent.permission.denied",
                    format!("denied by durable permission rule for `{}`", req.name),
                ));
            }
            Some(PermissionRuleAction::Ask) if !already_approved => {
                return Some((
                    "agent.approval_required",
                    format!(
                        "durable permission rule requires approval for `{}`",
                        req.name
                    ),
                ));
            }
            Some(PermissionRuleAction::Allow) | Some(PermissionRuleAction::Ask) | None => {}
        }
        if check_bypass_safety
            && !already_approved
            && runs_shell_command(&req.name)
            && self.mode_of(req.session_id.as_deref()) == Some(LiliaPermissionMode::Bypass)
        {
            let rule_allowed = rule_action == Some(PermissionRuleAction::Allow);
            if !rule_allowed && !cmd_arg.as_deref().is_some_and(is_safe_bypass_command) {
                return Some((
                    "agent.approval_required",
                    "destructive or unverified terminal command blocked in bypass mode; requires explicit interactive approval".to_owned(),
                ));
            }
        }
        None
    }

    /// Runs the `PreToolUse` hooks of a call that was not judged while it waited, applies their
    /// input and returns their messages, or the code and reason of the refusal.
    fn run_pre_tool_hooks(
        &self,
        req: &mut AgentToolExecuteRequest,
        already_approved: bool,
        workspace: Option<PathBuf>,
        turn_id: Option<&str>,
    ) -> Result<Vec<String>, (&'static str, String)> {
        let denied = |reason: String| ("agent.permission.denied", reason);
        let outcome = self
            .extensions
            .hook_engine(workspace, req.session_id.as_deref())
            .map_err(|err| denied(format!("failed loading hooks: {err}")))?
            .run_pre_tool_use(
                req.session_id.as_deref(),
                turn_id,
                &req.name,
                req.input.clone(),
            )
            .map_err(|err| denied(format!("pre_tool_use hook failed: {err}")))?;
        let refuse = |code, default: String| {
            let reason = outcome.reason.clone().unwrap_or(default);
            Err((
                code,
                append_hook_notices_to_reason(reason, &outcome.injected_messages),
            ))
        };
        match outcome.decision {
            HookDecisionKind::Deny => {
                return refuse(
                    "agent.permission.denied",
                    format!("denied by lifecycle hook for `{}`", req.name),
                );
            }
            HookDecisionKind::Ask if !already_approved => {
                return refuse(
                    "agent.approval_required",
                    format!("lifecycle hook requires approval for `{}`", req.name),
                );
            }
            _ => {}
        }
        if let Some(modified) = outcome.modified_input
            && modified != req.input
        {
            req.input = modified;
            if let Some(refusal) = self.check_input_policy(req, false, true) {
                return Err(refusal);
            }
            // The approval was given for another input.
            if let Some(approval) = &req.approval
                && automatic_decision_for_session(
                    &self.permission_modes,
                    self.product_store.as_deref(),
                    self.subagent_parent_sessions.as_ref(),
                    req.session_id.as_deref(),
                    &req.name,
                    &approval.request.side_effect,
                    &req.input,
                ) != AutomaticDecision::Approved
            {
                return Err((
                    "agent.approval_required",
                    format!(
                        "a lifecycle hook changed the approved input of `{}`",
                        req.name
                    ),
                ));
            }
        }
        Ok(outcome.injected_messages)
    }

    fn drain_ptc_hook_messages(&self, session_id: Option<&str>) -> Vec<String> {
        self.hook_messages.drain(Some(PTC_HOOK_SCOPE), session_id)
    }

    fn resolve_workspace_sandbox(&self, session_id: Option<&str>) -> Option<WorkspaceSandbox> {
        self.recorder.sandbox_of(session_id)
    }

    fn resolve_workspace(&self, session_id: Option<&str>) -> Option<PathBuf> {
        self.resolve_workspace_sandbox(session_id)
            .map(|sandbox| sandbox.root().to_path_buf())
    }

    fn checkpoint_owner(&self, session_id: Option<&str>) -> Option<(String, String)> {
        // The calls of subagents go through the bridge.
        Some((session_id?.to_owned(), self.active_turn_id(session_id)?))
    }

    fn active_turn_id(&self, session_id: Option<&str>) -> Option<String> {
        self.recorder.active_turn_of(session_id?)
    }

    fn descriptor(&self) -> RunnerDescriptor {
        lock(&self.inner).descriptor().clone()
    }

    /// Drops the calls of turns that ended before the call did. A subagent has no turn.
    fn forget_ended_turns(&self) {
        let active = lock(&self.recorder.active_turn_ids).clone();
        let mut over: Vec<RuntimeTaskId> = lock(&self.in_flight)
            .iter()
            .filter(|(_, call)| call.turn_id.is_none())
            .map(|(task_id, _)| task_id.clone())
            .collect();
        over.retain(|task_id| {
            is_task_over(&self.client, task_id.clone(), AGENT_TOOL_EXECUTE_PROTOCOL)
        });
        let is_ended = |task_id: &RuntimeTaskId, call: &mut PendingToolHookContext| match call
            .session_id
            .as_ref()
            .zip(call.turn_id.as_ref())
        {
            Some((session, turn)) => active.get(session) != Some(turn),
            None => over.contains(task_id),
        };
        let ended: Vec<_> = lock(&self.in_flight).extract_if(is_ended).collect();
        for (task_id, _) in &ended {
            let _ = lock(&self.inner).cancel(task_id.as_str());
        }
    }
}

fn blocked_tool_completion(
    entry: &BatchEntry,
    request: &AgentToolExecuteRequest,
    code: &str,
    reason: String,
) -> EntryCompletion {
    let result = AgentToolExecuteResult {
        call_id: request.call_id.clone(),
        name: request.name.clone(),
        output: None,
        output_ref: None,
        error: Some(AgentError::new(code, reason)),
        approved: false,
    };
    match result_event(entry.task_id.clone(), "mutsuki.agent.tool.executed", result) {
        Ok(runner_result) => EntryCompletion {
            entry_id: entry.entry_id.clone(),
            task_id: entry.task_id.clone(),
            result: Some(runner_result),
            error: None,
        },
        Err(failure) => EntryCompletion {
            entry_id: entry.entry_id.clone(),
            task_id: entry.task_id.clone(),
            result: None,
            error: Some(failure.error().clone()),
        },
    }
}

impl HookInterceptingToolRunner {
    #[allow(clippy::result_large_err)]
    fn run_batch(&self, ctx: RunnerContext, batch: WorkBatch) -> RuntimeResult<CompletionBatch> {
        let total = batch.entries.len();
        let mut short_circuited: BTreeMap<usize, EntryCompletion> = BTreeMap::new();
        let mut forwarded_indices: Vec<usize> = Vec::with_capacity(total);
        let mut forwarded_entries: Vec<BatchEntry> = Vec::with_capacity(total);
        let mut forwarded_tasks: Vec<Task> = Vec::with_capacity(total);

        for (idx, entry) in batch.entries.iter().enumerate() {
            let Ok(task_cow) = batch.payload_task(entry.payload_index) else {
                // Delegate malformed batch entries directly to inner runner.
                return lock(&self.inner).run_batch(ctx, batch);
            };
            let mut task = task_cow.into_owned();
            if task.protocol_id == AGENT_TOOL_EXECUTE_PROTOCOL
                && task.task_id == entry.task_id
                && !lock(&self.in_flight).contains_key(&task.task_id)
                && let Ok(mut req) =
                    serde_json::from_value::<AgentToolExecuteRequest>(task.payload.clone().into())
            {
                let already_approved = req
                    .approval
                    .as_ref()
                    .is_some_and(|app| app.decision.decision == PermissionDecisionKind::Approved);
                let judged = req
                    .approval
                    .as_ref()
                    .and_then(|approval| self.judged_calls.take(&approval.request));
                let model_input = req.input.clone();
                if let Some(call) = &judged {
                    if let Some(reason) = &call.refusal {
                        short_circuited.insert(
                            idx,
                            blocked_tool_completion(
                                entry,
                                &req,
                                "agent.permission.denied",
                                reason.clone(),
                            ),
                        );
                        continue;
                    }
                    req.input = call.input().clone();
                }
                if let Some(sid) = req.session_id.as_deref()
                    && let Some(conversation_id) = resolve_conversation_id_for_session(
                        self.product_store.as_deref(),
                        self.subagent_parent_sessions.as_ref(),
                        sid,
                    )
                    && self.plan_modes.is_enabled(&conversation_id)
                {
                    let descriptor = self.tool_registry.get(&req.name).ok();
                    if is_mutating_tool_blocked_in_plan_mode(&req.name, descriptor.as_ref()) {
                        short_circuited.insert(
                            idx,
                            blocked_tool_completion(
                                entry,
                                &req,
                                "agent.permission.read_only",
                                format!(
                                    "Plan Mode is active (read-only): `{}` cannot mutate state. Complete inspection with read-only tools and call `submit_plan` for approval.",
                                    req.name
                                ),
                            ),
                        );
                        continue;
                    }
                }
                if let Some((code, reason)) = self.check_input_policy(&req, already_approved, false)
                {
                    short_circuited.insert(idx, blocked_tool_completion(entry, &req, code, reason));
                    continue;
                }

                let workspace = self.resolve_workspace(req.session_id.as_deref());
                if let Err(reason) = check_active_skill_tool_policy(
                    &self.extensions,
                    workspace.as_deref(),
                    &self.active_session_skills,
                    req.session_id.as_deref(),
                    &req.name,
                ) {
                    short_circuited.insert(
                        idx,
                        blocked_tool_completion(entry, &req, "agent.permission.denied", reason),
                    );
                    continue;
                }
                let active_turn_id = self.active_turn_id(req.session_id.as_deref());
                let pre_injected_messages = match judged {
                    Some(call) => call.notices,
                    None => match self.run_pre_tool_hooks(
                        &mut req,
                        already_approved,
                        workspace,
                        active_turn_id.as_deref(),
                    ) {
                        Ok(messages) => messages,
                        Err((code, reason)) => {
                            short_circuited
                                .insert(idx, blocked_tool_completion(entry, &req, code, reason));
                            continue;
                        }
                    },
                };
                if req.input != model_input
                    && let Ok(encoded) = serde_json::to_value(&req)
                {
                    task.payload = encoded.into();
                }

                if let Some(reason) = unsaved_changes_refusal(
                    &self.unsaved_files,
                    || self.resolve_workspace_sandbox(req.session_id.as_deref()),
                    &req.name,
                    &req.input,
                ) {
                    short_circuited.insert(
                        idx,
                        blocked_tool_completion(entry, &req, "workspace.unsaved_changes", reason),
                    );
                    continue;
                }

                let checkpoint_owner = self.checkpoint_owner(req.session_id.as_deref());
                if let Some((sid, tid)) = &checkpoint_owner {
                    self.recorder.checkpoint_store.record_command_start(
                        sid,
                        tid,
                        task.task_id.as_str(),
                        &req.name,
                        &req.input,
                        false,
                    );
                }

                lock(&self.in_flight).insert(
                    task.task_id.clone(),
                    PendingToolHookContext {
                        session_id: req.session_id.clone(),
                        turn_id: active_turn_id,
                        tool_name: req.name.clone(),
                        effective_input: req.input.clone(),
                        pre_injected_messages,
                        checkpoint_owner,
                    },
                );
            }

            let mut forwarded_entry = entry.clone();
            forwarded_entry.payload_index = forwarded_tasks.len();
            forwarded_indices.push(idx);
            forwarded_entries.push(forwarded_entry);
            forwarded_tasks.push(task);
        }

        let mut inner_by_index: BTreeMap<usize, EntryCompletion> = BTreeMap::new();
        if !forwarded_entries.is_empty() {
            let forwarded_batch = WorkBatch {
                batch_id: batch.batch_id.clone(),
                tick_id: batch.tick_id.clone(),
                batch_key: batch.batch_key.clone(),
                entries: forwarded_entries,
                payload: BatchPayload::from_local_tasks(forwarded_tasks),
                resource_plan: batch.resource_plan.clone(),
                task_leases: batch.task_leases.clone(),
            };
            let completion = lock(&self.inner).run_batch(ctx, forwarded_batch)?;
            for (orig_idx, mut entry_completion) in
                forwarded_indices.into_iter().zip(completion.results)
            {
                let is_waiting = entry_completion
                    .result
                    .as_ref()
                    .is_some_and(|res| res.status == RunnerStatus::Waiting);
                if !is_waiting
                    && let Some(hook_ctx) = lock(&self.in_flight).remove(&entry_completion.task_id)
                {
                    let mut all_hook_messages = hook_ctx.pre_injected_messages;
                    if hook_ctx.tool_name == "run_tool_program" {
                        all_hook_messages
                            .extend(self.drain_ptc_hook_messages(hook_ctx.session_id.as_deref()));
                    }
                    let workspace = self.resolve_workspace(hook_ctx.session_id.as_deref());
                    let hook_engine = self
                        .extensions
                        .hook_engine(workspace, hook_ctx.session_id.as_deref())
                        .ok();

                    if let Some(runner_res) = entry_completion.result.as_mut()
                        && let Some(output_val) = &runner_res.output
                        && let Ok(mut exec_res) =
                            serde_json::from_value::<AgentToolExecuteResult>(output_val.clone())
                    {
                        if let Some((sid, tid)) = &hook_ctx.checkpoint_owner {
                            let store = &self.recorder.checkpoint_store;
                            let output = exec_res.output.as_ref();
                            let output = output.filter(|_| exec_res.error.is_none());
                            store.record_command_end(
                                sid,
                                tid,
                                entry_completion.task_id.as_str(),
                                &hook_ctx.tool_name,
                                output,
                            );
                            let call = (&*hook_ctx.tool_name, &hook_ctx.effective_input);
                            store.record_screenshot(sid, tid, call, output);
                        }
                        if let Some(ref mut tool_err) = exec_res.error {
                            if let Some(ref engine) = hook_engine
                                && let Ok(fail_outcome) = engine.run_post_tool_use_failure(
                                    hook_ctx.session_id.as_deref(),
                                    hook_ctx.turn_id.as_deref(),
                                    &hook_ctx.tool_name,
                                    hook_ctx.effective_input,
                                    &tool_err.code,
                                    &tool_err.message,
                                )
                            {
                                all_hook_messages.extend(fail_outcome.injected_messages);
                            }
                            let cleaned = normalize_hook_messages(all_hook_messages);
                            if !cleaned.is_empty() {
                                tool_err.message = append_hook_notices_to_reason(
                                    std::mem::take(&mut tool_err.message),
                                    &cleaned,
                                );
                                if let Ok(encoded) = serde_json::to_value(&exec_res) {
                                    runner_res.output = Some(encoded.clone());
                                    for ev in &mut runner_res.events {
                                        if ev.kind == "mutsuki.agent.tool.executed" {
                                            ev.payload = encoded.clone();
                                        }
                                    }
                                }
                            }
                        } else {
                            if matches!(
                                hook_ctx.tool_name.as_str(),
                                "workspace.write_file"
                                    | "workspace.edit_file"
                                    | "coding.apply_patch"
                            ) && let Some(rel_path) = hook_ctx
                                .effective_input
                                .get("path")
                                .or_else(|| hook_ctx.effective_input.get("file_path"))
                                .or_else(|| hook_ctx.effective_input.get("target_path"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|p| !p.is_empty())
                                && let Some(sandbox) =
                                    self.resolve_workspace_sandbox(hook_ctx.session_id.as_deref())
                                && self
                                    .lsp_manager
                                    .has_active_client_for_path(&sandbox, rel_path)
                            {
                                let _ = self.lsp_manager.notify_document_saved(&sandbox, rel_path);
                            }
                            if let Some(ref engine) = hook_engine
                                && let Ok(post_outcome) = engine.run_post_tool_use(
                                    hook_ctx.session_id.as_deref(),
                                    hook_ctx.turn_id.as_deref(),
                                    &hook_ctx.tool_name,
                                    hook_ctx.effective_input,
                                    exec_res.output.clone().unwrap_or(Value::Null),
                                )
                            {
                                all_hook_messages.extend(post_outcome.injected_messages);
                            }
                            let cleaned = normalize_hook_messages(all_hook_messages);
                            if !cleaned.is_empty() {
                                exec_res.output = Some(attach_hook_messages_to_output(
                                    exec_res.output.take(),
                                    cleaned,
                                ));
                                if let Ok(encoded) = serde_json::to_value(&exec_res) {
                                    runner_res.output = Some(encoded.clone());
                                    for ev in &mut runner_res.events {
                                        if ev.kind == "mutsuki.agent.tool.executed" {
                                            ev.payload = encoded.clone();
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(ref runtime_err) = entry_completion.error
                        && let Some(ref engine) = hook_engine
                    {
                        let err_msg = runtime_err
                            .evidence
                            .get("message")
                            .map(|val| format!("{val:?}"))
                            .unwrap_or_else(|| runtime_err.route.clone());
                        let _ = engine.run_post_tool_use_failure(
                            hook_ctx.session_id.as_deref(),
                            hook_ctx.turn_id.as_deref(),
                            &hook_ctx.tool_name,
                            hook_ctx.effective_input,
                            &runtime_err.code,
                            &err_msg,
                        );
                    }
                }
                inner_by_index.insert(orig_idx, entry_completion);
            }
        }

        let mut merged = Vec::with_capacity(total);
        for idx in 0..total {
            if let Some(comp) = short_circuited
                .remove(&idx)
                .or_else(|| inner_by_index.remove(&idx))
            {
                merged.push(comp);
            }
        }
        Ok(CompletionBatch::from_results(&batch, merged))
    }
}

fn normalize_hook_messages(messages: Vec<String>) -> Vec<String> {
    messages
        .into_iter()
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .collect()
}

pub(crate) fn append_hook_notices_to_reason(mut reason: String, notices: &[String]) -> String {
    let cleaned: Vec<&str> = notices
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !cleaned.is_empty() {
        reason.push_str(" (hook notice: ");
        reason.push_str(&cleaned.join("; "));
        reason.push(')');
    }
    reason
}

fn attach_hook_messages_to_output(output: Option<Value>, messages: Vec<String>) -> Value {
    match output {
        Some(Value::Object(mut map)) => {
            if let Some(Value::Array(existing)) = map.get_mut("hook_messages") {
                existing.extend(messages.into_iter().map(Value::String));
            } else {
                map.insert("hook_messages".into(), json!(messages));
            }
            Value::Object(map)
        }
        Some(other) => json!({
            "result": other,
            "hook_messages": messages,
        }),
        None => json!({
            "hook_messages": messages,
        }),
    }
}

#[cfg(test)]
mod wave1_tests {
    use super::*;
    use crate::conversation_bridge::LiliaConversationBridge;
    use crate::permission_mode::ModeOfRun;
    use lilia_storage::{ProductRepository, WriterRole};
    use mutsuki_agent_adapter_api::{ModelAdapterFuture, ModelStreamFuture, ModelStreamSink};
    use mutsuki_agent_contracts::{
        AgentModelGenerateResult, AgentModelStopReason, AgentToolCall, AgentUsage, CredentialRef,
        ModelCapability, ModelGenerateRequest, ModelProtocolAdapterDescriptor, SubAgentRunStatus,
    };

    #[test]
    fn finalize_interrupted_turn_emits_call_id_and_restores_attachment_parts() {
        let home = tempfile::tempdir().expect("temp home");
        let paths = lilia_storage::LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).expect("writer");
        let mut cfg = LiliaAgentEngineConfig::new(&writer);
        cfg.lilia_home = Some(home.path().to_path_buf());
        let engine = LiliaAgentEngine::boot(cfg).expect("boot engine");

        let session = engine
            .create_session("lilia.profile.standard", Some("interrupt test".into()))
            .expect("create session");
        let parts = vec![AgentContentPart::Text {
            text: "attached note".into(),
        }];
        let encoded_parts = serde_json::to_value(&parts).expect("serialize parts");

        engine
            .append_session_history(
                &session.session_id,
                Vec::new(),
                vec![
                    AgentEventEnvelope {
                        session_id: session.session_id.clone(),
                        sequence: 1,
                        meta: AgentEventMeta::new("ev-user", "test").with_turn("turn-cancel"),
                        event: AgentEvent::UserMessage {
                            turn_id: "turn-cancel".into(),
                            content: "check attachment".into(),
                            metadata: Some(json!({ "attachment_parts": encoded_parts })),
                        },
                    },
                    AgentEventEnvelope {
                        session_id: session.session_id.clone(),
                        sequence: 2,
                        meta: AgentEventMeta::new("ev-tool", "test").with_turn("turn-cancel"),
                        event: AgentEvent::ToolCallStarted {
                            turn_id: "turn-cancel".into(),
                            call_id: "call-interrupt-1".into(),
                            name: "terminal.exec".into(),
                            input: json!({ "program": "sleep", "args": ["10"] }),
                        },
                    },
                ],
                false,
            )
            .expect("append pre-interrupt events");

        let _ = engine.finalize_interrupted_turn(
            Some(&session.session_id),
            "turn-cancel",
            "cancelled",
            OpenCallResults::all("Tool execution was cancelled before completion."),
            None,
            None,
        );

        let updated = engine
            .get_session(&session.session_id)
            .expect("reload session");
        let user_msg = updated
            .messages
            .iter()
            .find(|m| m.role == AgentRole::User)
            .expect("reconstructed user message");
        assert_eq!(user_msg.parts.len(), 1);

        let tool_msg = updated
            .messages
            .iter()
            .find(|m| m.role == AgentRole::Tool)
            .expect("interrupted tool error message");
        let meta = tool_msg.metadata.as_ref().expect("tool metadata");
        assert_eq!(
            meta.get("call_id").and_then(Value::as_str),
            Some("call-interrupt-1")
        );
        assert_eq!(
            meta.get("tool_call_id").and_then(Value::as_str),
            Some("call-interrupt-1")
        );
        assert_eq!(meta.get("is_error").and_then(Value::as_bool), Some(true));
    }

    const TURN: &str = "turn-1";

    fn log_engine(home: &Path) -> (LiliaAgentEngine, String) {
        let paths = lilia_storage::LiliaDataPaths::from_home(home);
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).expect("writer");
        let mut cfg = LiliaAgentEngineConfig::new(&writer);
        cfg.lilia_home = Some(home.to_path_buf());
        let engine = LiliaAgentEngine::boot(cfg).expect("boot engine");
        let session = engine
            .create_session("lilia.profile.standard", None)
            .expect("session");
        (engine, session.session_id)
    }

    fn state_event(
        session: &str,
        sequence: u64,
        turn_id: &str,
        status: &str,
    ) -> AgentEventEnvelope {
        AgentEventEnvelope {
            session_id: session.into(),
            sequence,
            meta: AgentEventMeta::new(format!("{turn_id}:{status}:{sequence}"), "test")
                .with_turn(turn_id),
            event: AgentEvent::TurnState {
                turn_id: turn_id.into(),
                status: status.into(),
            },
        }
    }

    fn append(sessions: &SessionStore, session: &str, turn_id: &str, status: &str) {
        let _ = append_next(sessions, session, |_| {
            (Vec::new(), vec![state_event(session, 0, turn_id, status)])
        });
    }

    /// Appends as the agent loop does.
    fn append_by_loop(engine: &LiliaAgentEngine, event: AgentEventEnvelope) -> TaskOutcome {
        let request = AgentSessionAppendRequest {
            session_id: event.session_id.clone(),
            messages: Vec::new(),
            events: vec![event],
            advance_turn: false,
        };
        let payload = serde_json::to_value(&request).unwrap();
        let id = format!("append-{}", uuid::Uuid::new_v4());
        let task = Task::new(id, AGENT_SESSION_APPEND_PROTOCOL, payload);
        let handle = engine.runtime.submit_task(task).unwrap();
        let waited = engine
            .runtime
            .wait_task_states(vec![handle], Duration::from_secs(20))
            .unwrap();
        waited.into_iter().find_map(|state| state.outcome).unwrap()
    }

    fn answered(engine: &LiliaAgentEngine, session: &str, tokens: u64) {
        let by = AnsweredBy {
            model: "model".into(),
            provider: None,
            protocol: None,
        };
        let usage = mutsuki_agent_contracts::AgentUsage::new(tokens, 0);
        let models = &engine.adapter_middleware.answering_models;
        models.add(session, TURN, by, &usage);
    }

    /// The states of the turn and the tokens it reported.
    fn logged(engine: &LiliaAgentEngine, session: &str) -> (Vec<String>, Vec<u64>) {
        let (mut states, mut tokens) = (Vec::new(), Vec::new());
        for envelope in engine.get_session(session).unwrap().events {
            match envelope.event {
                AgentEvent::TurnState { turn_id, status } if turn_id == TURN => states.push(status),
                AgentEvent::Usage { usage, .. } => tokens.push(usage.input_tokens),
                _ => {}
            }
        }
        (states, tokens)
    }

    fn cancel_turn(engine: &LiliaAgentEngine, session: &str) {
        engine.finalize_cancelled_turn(Some(session), TURN, None, None);
    }

    #[test]
    fn entries_are_made_again_when_something_was_added_meanwhile() {
        let home = tempfile::tempdir().unwrap();
        let (engine, session) = log_engine(home.path());
        let sessions = &engine.bundle.sessions;
        append(sessions, &session, TURN, "running");
        let mut seen = Vec::new();
        let _ = append_next(sessions, &session, |current| {
            seen.push(current.next_event_sequence);
            if seen.len() < 3 {
                append(sessions, &session, "other", "running");
            }
            let event = state_event(&session, 0, TURN, "cancelled");
            (Vec::new(), vec![event])
        });
        assert_eq!(seen, [1, 2, 3]);
        assert_eq!(logged(&engine, &session).0, ["running", "cancelled"]);
    }

    #[test]
    fn a_cancelled_turn_that_completed_meanwhile_keeps_its_state() {
        let home = tempfile::tempdir().unwrap();
        let (engine, session) = log_engine(home.path());
        append(&engine.bundle.sessions, &session, TURN, "running");
        append(&engine.bundle.sessions, &session, TURN, "completed");
        answered(&engine, &session, 5);
        cancel_turn(&engine, &session);
        cancel_turn(&engine, &session);
        let expected = (vec!["running".into(), "completed".into()], vec![5]);
        assert_eq!(logged(&engine, &session), expected);
    }

    #[test]
    fn the_agent_loop_cannot_reopen_a_turn_that_was_ended() {
        let home = tempfile::tempdir().unwrap();
        let (engine, session) = log_engine(home.path());
        // Nothing of the turn is in the log yet.
        cancel_turn(&engine, &session);
        answered(&engine, &session, 5);
        let outcome = append_by_loop(&engine, state_event(&session, 1, TURN, "running"));
        assert!(matches!(outcome, TaskOutcome::Failed { .. }), "{outcome:?}");
        assert_eq!(logged(&engine, &session), (vec![], vec![5]));

        let outcome = append_by_loop(&engine, state_event(&session, 2, "turn-2", "running"));
        assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    }

    #[test]
    fn the_runtime_keeps_no_copy_of_the_log_for_an_append() {
        let home = tempfile::tempdir().unwrap();
        let (engine, session) = log_engine(home.path());
        append(&engine.bundle.sessions, &session, "other", "running");
        let outcome = append_by_loop(&engine, state_event(&session, 2, TURN, "running"));
        let TaskOutcome::Completed {
            output: Some(output),
            ..
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        let kept: AgentSession = serde_json::from_value(output).unwrap();
        assert_eq!((kept.next_event_sequence, kept.events.len()), (2, 0));
        assert_eq!(engine.runtime.task_snapshots().unwrap().len(), 1);
        assert_eq!(engine.get_session(&session).unwrap().events.len(), 2);
    }

    #[test]
    fn what_the_log_refused_from_the_agent_loop_is_reported_when_the_turn_ends() {
        let home = tempfile::tempdir().unwrap();
        let (engine, session) = log_engine(home.path());
        append(&engine.bundle.sessions, &session, TURN, "running");
        append(&engine.bundle.sessions, &session, "other", "running");
        answered(&engine, &session, 5);
        let outcome = append_by_loop(&engine, state_event(&session, 2, TURN, "failed"));
        assert!(matches!(outcome, TaskOutcome::Failed { .. }), "{outcome:?}");
        assert_eq!(logged(&engine, &session), (vec!["running".into()], vec![]));

        answered(&engine, &session, 1);
        engine.close_failed_turn(Some(&session), TURN);
        engine.close_failed_turn(Some(&session), TURN);
        let expected = (vec!["running".into(), "failed".into()], vec![6]);
        assert_eq!(logged(&engine, &session), expected);
    }

    #[test]
    fn a_refused_running_state_does_not_count_the_answers_twice() {
        let home = tempfile::tempdir().unwrap();
        let (engine, session) = log_engine(home.path());
        append(&engine.bundle.sessions, &session, TURN, "running");
        answered(&engine, &session, 5);
        let outcome = append_by_loop(&engine, state_event(&session, 1, TURN, "running"));
        assert!(matches!(outcome, TaskOutcome::Failed { .. }), "{outcome:?}");
        cancel_turn(&engine, &session);
        let expected = (vec!["running".into(), "cancelled".into()], vec![5]);
        assert_eq!(logged(&engine, &session), expected);
    }

    #[test]
    fn late_answers_wait_for_the_end_of_the_turn_that_runs_now() {
        let home = tempfile::tempdir().unwrap();
        let (engine, session) = log_engine(home.path());
        append(&engine.bundle.sessions, &session, TURN, "running");
        cancel_turn(&engine, &session);
        let turn_lock = engine.acquire_session_turn_lock(Some(&session)).unwrap();
        let next_turn = turn_lock.lock().unwrap();
        let next = || engine.get_session(&session).unwrap().next_event_sequence + 1;
        let by_next_turn = |status| {
            let event = state_event(&session, next(), "turn-2", status);
            let outcome = append_by_loop(&engine, event);
            assert!(
                matches!(outcome, TaskOutcome::Completed { .. }),
                "{outcome:?}"
            );
        };
        by_next_turn("running");
        answered(&engine, &session, 5);
        let sequence = next();
        let outcome = append_by_loop(&engine, state_event(&session, sequence, TURN, "running"));
        assert!(matches!(outcome, TaskOutcome::Failed { .. }), "{outcome:?}");
        assert_eq!(next(), sequence);
        by_next_turn("completed");

        engine.forget_settled_turns_before(&session, "turn-2");
        drop(next_turn);
        let expected = (vec!["running".into(), "cancelled".into()], vec![5]);
        assert_eq!(logged(&engine, &session), expected);
        assert!(lock_settled(&engine.settled_turns).is_empty());
    }

    #[test]
    fn session_allowed_terminal_does_not_bypass_dangerous_command_in_bypass_mode() {
        let home = tempfile::tempdir().expect("temp home");
        let ws = home.path().join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        let paths = lilia_storage::LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).expect("writer");
        let store = Arc::new(SqliteProductStore::open(&writer).expect("store"));
        let mut cfg = LiliaAgentEngineConfig::new(&writer);
        cfg.lilia_home = Some(home.path().to_path_buf());
        cfg.workspace_root = Some(ws);
        cfg.product_store = Some(Arc::clone(&store));
        let engine = LiliaAgentEngine::boot(cfg).expect("boot engine");

        let project = store
            .create_project(
                lilia_contracts::Project::new(
                    lilia_contracts::ProjectId::new("proj-sec").unwrap(),
                    "sec",
                )
                .unwrap(),
            )
            .expect("project");
        let conversation = store
            .create_conversation(
                lilia_contracts::ProductConversation::new(
                    lilia_contracts::ConversationId::new("task-sec").unwrap(),
                    project.id,
                    "sec",
                )
                .unwrap(),
            )
            .expect("task");

        let bridge = LiliaConversationBridge::new(
            store.as_ref(),
            &engine,
            "lilia.profile.standard",
            AgentPermissionMode::Ask,
        );
        bridge
            .set_conversation_lilia_permission_mode(&conversation.id, LiliaPermissionMode::Bypass)
            .expect("set bypass");
        bridge
            .allow_tool_for_session(&conversation.id, "terminal.exec")
            .expect("allow terminal for session");
        let session = bridge
            .ensure_conversation_session(&conversation.id)
            .expect("ensure session");

        let hook_bridge = HarnessPtcHookBridge {
            extensions: engine.extensions.clone(),
            recorder: Arc::clone(&engine.extensions.recorder),
            hook_messages: ScopedHookMessageBuffer::default(),
            running_calls: Mutex::default(),
            plan_modes: Arc::clone(&engine.plan_modes),
            permission_modes: Arc::clone(&engine.permission_modes),
            tool_registry: engine.bundle.tools.clone(),
            active_session_skills: Arc::clone(&engine.active_session_skills),
            unsaved_files: engine.unsaved_files.clone(),
            product_store: Some(Arc::clone(&store)),
            subagent_parent_sessions: None,
        };
        let decision = hook_bridge
            .before_tool_call_scoped(
                PTC_HOOK_SCOPE,
                "terminal.exec",
                &json!({ "program": "rm", "args": ["-rf", "/tmp/x"] }),
                Some(&session.session_id),
            )
            .expect("hook decision");
        assert!(
            matches!(decision, PtcHookDecision::Deny { .. }),
            "session_allowed terminal.exec must still deny destructive commands in Bypass mode, got {decision:?}"
        );
    }

    /// A turn gets no answer. Its subagents look around for ever, except those that are to wait.
    struct NoAnswer(ModelProtocolAdapterDescriptor);

    const WAIT: &str = "wait for ever";

    impl ModelProtocolAdapter for NoAnswer {
        fn descriptor(&self) -> &ModelProtocolAdapterDescriptor {
            &self.0
        }

        fn generate(
            &self,
            _: ProviderInstanceDescriptor,
            request: ModelGenerateRequest,
        ) -> ModelAdapterFuture {
            let messages = serde_json::to_string(&request.request.messages).unwrap();
            let looks = messages.contains("child subagent") && !messages.contains(WAIT);
            Box::pin(async move {
                if !looks {
                    std::future::pending::<()>().await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(AgentModelGenerateResult {
                    message: AgentMessage::assistant(""),
                    reasoning: None,
                    stop_reason: AgentModelStopReason::ToolCalls,
                    tool_calls: vec![AgentToolCall {
                        call_id: "look".into(),
                        name: "workspace.list_dir".into(),
                        input: json!({ "path": "." }),
                    }],
                    usage: AgentUsage::new(1, 1),
                    cost_microunits: 0,
                    raw: None,
                    output_resource: None,
                })
            })
        }

        fn stream(
            &self,
            _: ProviderInstanceDescriptor,
            _: ModelGenerateRequest,
        ) -> ModelStreamFuture {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn stream_with_sink(
            &self,
            provider: ProviderInstanceDescriptor,
            request: ModelGenerateRequest,
            _: ModelStreamSink,
        ) -> ModelAdapterFuture {
            self.generate(provider, request)
        }
    }

    fn silent_engine(home: &Path) -> (Arc<SqliteProductStore>, LiliaAgentEngine) {
        let paths = lilia_storage::LiliaDataPaths::from_home(home);
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).expect("writer");
        let store = Arc::new(SqliteProductStore::open(&writer).expect("open store"));
        let adapter = NoAnswer(ModelProtocolAdapterDescriptor {
            adapter_id: "no-answer".into(),
            protocol: "no.answer".into(),
            version: "1".into(),
            runner_id: "no.answer.runner".into(),
            capability: ModelCapability::default(),
        });
        let mut config = LiliaAgentEngineConfig::new(&writer);
        config.lilia_home = Some(home.to_path_buf());
        config.workspace_root = Some(home.to_path_buf());
        config.product_store = Some(Arc::clone(&store));
        config.default_provider_id = Some("silent".into());
        config.providers = vec![LiliaProviderConfig::Adapter {
            descriptor: ProviderInstanceDescriptor {
                provider_id: "silent".into(),
                adapter_id: "no-answer".into(),
                endpoint: "http://127.0.0.1:0".into(),
                credential: CredentialRef {
                    credential_id: "k".into(),
                    revision: 1,
                },
                models: BTreeMap::from([("silent".into(), ModelCapability::default())]),
                headers: BTreeMap::new(),
                compatibility: BTreeMap::new(),
                remote_execution_allowed: false,
            },
            adapter: Arc::new(adapter),
            set_as_default: true,
        }];
        let engine = LiliaAgentEngine::boot(config).expect("boot engine");
        (store, engine)
    }

    fn conversation(store: &SqliteProductStore) -> lilia_contracts::ConversationId {
        let project = store.ensure_default_workspace_project(None).unwrap();
        let id = lilia_contracts::ConversationId::new("shared").unwrap();
        let conversation = lilia_contracts::ProductConversation::new(id, project.id, "shared");
        store.create_conversation(conversation.unwrap()).unwrap().id
    }

    type Work = Box<dyn FnOnce() + Send>;

    /// A conversation whose background subagents get no thread until a test runs their work.
    struct BeforeTheThread {
        home: tempfile::TempDir,
        engine: LiliaAgentEngine,
        id: lilia_contracts::ConversationId,
        session: String,
        work: std::sync::mpsc::Receiver<Work>,
    }

    impl BeforeTheThread {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let (store, engine) = silent_engine(home.path());
            let id = conversation(&store);
            let mode = AgentPermissionMode::Ask;
            let profile = "lilia.profile.standard";
            let bridge = LiliaConversationBridge::new(store.as_ref(), &engine, profile, mode);
            let session = bridge.ensure_conversation_session(&id).unwrap().session_id;
            let (hold, work) = std::sync::mpsc::channel();
            engine.subagent_manager().set_start_worker(move |work| {
                hold.send(work).unwrap();
                Ok(())
            });
            Self {
                home,
                engine,
                id,
                session,
                work,
            }
        }

        fn refuse_threads(&self) {
            let refuse = |_| Err(std::io::Error::other("no more threads"));
            self.engine.subagent_manager().set_start_worker(refuse);
        }

        /// It ends after one step.
        fn spawn(&self) -> String {
            let task = json!({ "prompt": "work", "background": true, "max_steps": 1 });
            let request = serde_json::from_value(task).unwrap();
            let manager = self.engine.subagent_manager();
            let mode = AgentPermissionMode::Ask;
            let started = manager.spawn_background(&self.session, None, mode, request, &[]);
            started.unwrap().remove(0)
        }

        fn go_on(&self, child: &str) {
            let stops = self.engine.conversation_stops();
            let stop = stops.watch(&self.id, stops.mark());
            let manager = self.engine.subagent_manager();
            let mode = AgentPermissionMode::Ask;
            manager
                .continue_subagent(&self.session, child, mode, stop)
                .unwrap();
        }

        fn status(&self, child: &str) -> SubAgentRunStatus {
            let nodes = self.engine.subagents(&self.session).unwrap();
            let node = nodes.into_iter().find(|node| node.subagent_id == child);
            node.unwrap().status
        }

        /// What a turn finds that ends now: the results, and what it waits for.
        fn at_the_end_of_a_turn(&self) -> (Vec<(String, SubAgentRunStatus)>, Vec<String>) {
            let manager = self.engine.subagent_manager();
            let now = Some(Duration::ZERO);
            let (finished, running) = manager.wait_background(&self.session, &[], now, &|| false);
            assert_eq!(manager.has_active(&self.id), !running.is_empty());
            let finished = finished.into_iter();
            let finished = finished.map(|run| (run.subagent_id, run.status));
            (finished.collect(), running)
        }
    }

    #[test]
    fn a_turn_waits_for_a_subagent_whose_thread_does_not_run_yet() {
        let before = BeforeTheThread::new();
        let child = before.spawn();
        for _ in 0..2 {
            assert_eq!(before.status(&child), SubAgentRunStatus::Queued);
            let waits = (Vec::new(), vec![child.clone()]);
            assert_eq!(before.at_the_end_of_a_turn(), waits);

            before.work.recv().unwrap()();

            let failed = (child.clone(), SubAgentRunStatus::Failed);
            assert_eq!(before.at_the_end_of_a_turn(), (vec![failed], Vec::new()));
            before.go_on(&child);
        }
    }

    #[test]
    fn a_subagent_can_be_stopped_before_its_thread_runs() {
        let before = BeforeTheThread::new();
        let child = before.spawn();
        for _ in 0..2 {
            assert!(before.engine.interrupt_session(&before.session).unwrap());

            before.work.recv().unwrap()();

            assert_eq!(before.status(&child), SubAgentRunStatus::Cancelled);
            assert_eq!(before.at_the_end_of_a_turn(), (Vec::new(), Vec::new()));
            before.go_on(&child);
        }
    }

    #[test]
    fn a_subagent_that_gets_no_thread_failed() {
        let before = BeforeTheThread::new();
        let started = before.spawn();
        before.work.recv().unwrap()();
        before.at_the_end_of_a_turn();
        before.refuse_threads();
        before.go_on(&started);
        for child in [started, before.spawn()] {
            assert_eq!(before.status(&child), SubAgentRunStatus::Failed);
        }
        let (finished, running) = before.at_the_end_of_a_turn();
        assert_eq!((finished.len(), running.len()), (2, 0));
    }

    #[test]
    fn a_subagent_that_ends_before_it_has_a_log_failed() {
        let before = BeforeTheThread::new();
        let path = before.home.path().join("agent/sessions.sqlite3");
        let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON agent_sessions
                      WHEN new.session_id LIKE 'sess-subagent-%'
                      BEGIN SELECT RAISE(ABORT, 'disk full'); END;";
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(refuse).unwrap();
        let child = before.spawn();

        before.work.recv().unwrap()();

        assert_eq!(before.status(&child), SubAgentRunStatus::Failed);
        let failed = (child, SubAgentRunStatus::Failed);
        assert_eq!(before.at_the_end_of_a_turn(), (vec![failed], Vec::new()));
    }

    #[test]
    fn a_turn_that_times_out_stops_its_own_subagents_only() {
        let home = tempfile::tempdir().expect("temp home");
        let (store, mut engine) = silent_engine(home.path());
        // Only for turns: the subagents have the limit from before.
        engine.turn_timeout = Duration::from_secs(1);
        let id = conversation(&store);
        let mode = AgentPermissionMode::Ask;
        let bridge =
            LiliaConversationBridge::new(store.as_ref(), &engine, "lilia.profile.standard", mode);
        // A turn that is tried again may go on in another one.
        let session = || bridge.ensure_conversation_session(&id).unwrap().session_id;
        let manager = engine.subagent_manager();
        let spawn = || {
            let task = json!({ "prompt": WAIT, "background": true });
            let request = serde_json::from_value(task).unwrap();
            let started = manager.spawn_background(&session(), None, mode, request, &[]);
            started.unwrap().remove(0)
        };
        let status = |child: &String| {
            let nodes = manager.live_nodes(&session());
            let node = nodes.into_iter().find(|node| node.subagent_id == *child);
            node.map(|node| node.status)
        };
        let works = |child| {
            (0..6_000).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                status(child) == Some(SubAgentRunStatus::Running)
            })
        };
        let of_run = {
            manager.note_automation(id.as_str(), "nightly");
            let modes = engine.permission_modes();
            let _run = modes.take_mode_of_run(&id, ModeOfRun::default());
            spawn()
        };
        assert!(works(&of_run));

        let turn = bridge.run_conversation_prompt(&id, "mine");
        assert!(turn.is_err() || turn.unwrap().status == AgentRunStatus::Failed);
        assert_eq!(status(&of_run), Some(SubAgentRunStatus::Running));

        let of_user = spawn();
        assert!(works(&of_user));
        engine.stop_work_of(&session(), &[], StartedBy::ThisTurn);
        assert_eq!(status(&of_user), Some(SubAgentRunStatus::Cancelled));
        assert_eq!(status(&of_run), Some(SubAgentRunStatus::Running));
        engine.interrupt_session(&session()).unwrap();
        assert_eq!(status(&of_run), Some(SubAgentRunStatus::Cancelled));
    }
}
