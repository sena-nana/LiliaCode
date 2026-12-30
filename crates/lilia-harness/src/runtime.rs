use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use lilia_contracts::{
    BrowserHostDecision, BrowserHostRequest, BrowserScope, BrowserState, ConversationId,
    ConversationWorkspace, ExpectedRevision, PluginUi, ProductConversation, Project, ProjectId,
    StepWait, SubagentContinueRefusal, TimelineProjectionEvent,
};
use lilia_plugin_browser::{
    BrowserBackend, BrowserConsoleLogEntry, BrowserHostDecisionReceipt, BrowserNetworkLogEntry,
    BrowserSessionManager,
};
use lilia_plugin_coding::{
    DEFAULT_MAX_DIFF_BYTES, GitBranchDetail, GitBranchInfo, GitCommitResult, GitConflictSide,
    GitDetailedStatusSnapshot, GitDiffResult, GitLogEntry, GitRemoteBranchInfo, GitStashEntry,
    GitStatusSnapshot, GitTransferResult, GitWorktreeCreated, LspFileDiagnostics, LspManager,
    WorktreeInfo,
};
use lilia_plugin_creator::{
    ActiveInterface, CreatorError, CreatorPluginConfig, CreatorPluginRuntime, PluginDeleteReceipt,
    PluginReloadReceipt, PluginUnloadReceipt, PluginValidationReport, ReloadOptions,
    RuntimeIntrospection, ScaffoldPluginRequest, ScaffoldPluginResult, UserPluginSummary,
    ValidationOptions, allow_user_plugin, create_user_plugin,
    delete_user_plugin as creator_delete_user_plugin, disable_user_plugin, enable_user_plugin,
    inspect_runtime as creator_inspect_runtime, list_user_plugins as creator_list_user_plugins,
    reload_user_plugin_live as creator_reload_user_plugin_live,
    validate_user_plugin as creator_validate_user_plugin,
    validate_user_plugin_with_options as creator_validate_user_plugin_with_options,
};
use lilia_plugin_extensions::{
    HookRule, HookScope, SkillDescriptor, SkillDiscoveryReport, SkillRegistry, SkillsConfig,
    SlashSkillInvocation, create_global_skill as write_global_skill,
    delete_global_skill as remove_global_skill,
    import_claude_settings_hooks as parse_claude_settings_hooks,
    is_skill_enabled as check_skill_enabled, set_skill_enabled as write_skill_enabled,
};
use lilia_plugin_mcp::{McpElicitationRequest, McpError};
use lilia_plugin_remote::{
    ActivePairingView, PairDeviceInput, PairedDeviceSummary, RemoteBridgeHandle,
    RemoteCommandHandler, RemoteControlManager, RemoteControlStatus, RemoteDispatchEnvelope,
    start_bridge,
};
use lilia_plugin_terminal::{PtySessionManager, TerminalExecutionTracker, TerminalStreamListener};
use lilia_plugin_web::{
    WebPluginConfig, WebSearchConfig, has_search_api_key,
    load_web_search_config as load_web_search_cfg, save_web_search_config as save_web_search_cfg,
    store_search_api_key,
};
use lilia_plugin_workspace::{WorkspaceError, WorkspaceResolver, WorkspaceSandbox};
use lilia_product::ProductService;
use lilia_storage::{
    DbError, HomeWriter, HomeWriterError, LegacyImportPreview, LegacyImportReport, LiliaDataPaths,
    MigrationRunRecord, PluginConsent, PluginRecord, PluginStart, ProjectCommand, ProjectConsent,
    SqliteProductStore, WriterRole, ensure_product_schema_supported,
    execute_legacy_import as run_legacy_import, list_migration_runs as query_migration_runs,
    preview_legacy_import as inspect_legacy_import,
};
use mutsuki_agent_contracts::{
    AgentContentPart, AgentMessage, AgentPermissionMode, AgentRunResult, AgentRuntimeProfile,
    AgentSession, InteractionRequest, InteractionResolution, PermissionDecision,
};
use mutsuki_runtime_host::{PluginLifetime, PluginScopeManager, ScopeId, ScopeSnapshot};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::attachments::{
    PreparedChatAttachment, prepare_clipboard_image_attachment, prepare_file_attachment,
};
use crate::automation_service::{
    AutomationRunRecord, AutomationService, AutomationSpec, SaveAutomationInput,
    now_unix_ms as automation_now_unix_ms,
};
use crate::checkpoint::{
    CheckpointRestorePreview, CheckpointRestoreResult, RestoreChoice, WorkspaceCheckpointSummary,
};
use crate::compact::{ContextCompactionOptions, ContextCompactionReport};
use crate::conversation_bridge::{
    ConversationAccessState, LiliaConversationBridge, PreparedConversationTurn,
};
use crate::conversation_stops::StopMark;
use crate::conversation_workspace::{
    PreparedWorkspace, WorkspaceRef, has_worktree, load_workspace, open_worktree, prepare_workspace,
};
use crate::directory_settings::DirectorySettings;
use crate::domain_views::{DomainSummary, read_domain_summary};
use crate::dropped_answers::{self, DroppedAnswers, DroppedFilesRestore};
use crate::editor_context::EditorContext;
use crate::engine::{
    ConversationStreamHandle, DEFAULT_MAX_WORKSPACE_READ_BYTES, DEFAULT_TURN_TIMEOUT_SECS,
    LiliaAgentEngine, LiliaAgentEngineConfig, LiliaProviderConfig, ReasoningEffort,
    SessionStreamHandle, TerminalStreamSubscription,
};
use crate::mcp_directories::WindowWorkspace;
use crate::memory_service::MemoryService;
use crate::mode::{LiliaMode, LiliaModeCapabilities, LiliaProfileSpec};
use crate::permission_mode::{LiliaPermissionMode, PermissionRule};
use crate::profile_store::{
    NamedCustomProfile, delete_custom_profile as remove_custom_profile,
    list_custom_profiles as read_custom_profiles, load_all_profile_specs,
    load_custom_profile as read_custom_profile, load_profile_spec,
    save_custom_profile as write_custom_profile, save_profile_spec,
};
use crate::project_commands::{self, ProjectCommandRequest};
use crate::prompt_engine::PromptAssemblyInspection;
use crate::provider_config::{
    DetectedEnvProvider, DiscoveredProviderModel, LiliaProviderPreset, LiliaProviderProfile,
    ProviderConnectionTestResult, builtin_provider_presets as catalog_provider_presets,
    delete_provider_profile as remove_provider_profile, delete_provider_secret,
    detect_env_providers as scan_env_providers, env_provider_template,
    list_provider_models as fetch_provider_models,
    list_provider_models_with_metadata as fetch_provider_models_with_metadata,
    load_provider_profiles, profile_to_provider_config,
    rename_provider_profile as rename_saved_provider_profile,
    save_provider_profile as persist_provider_profile,
    set_default_provider_profile as update_default_provider_profile,
    set_default_provider_profile_and_model as update_default_provider_profile_and_model,
    store_provider_secret_with_rotation, test_provider_connection as probe_provider_connection,
};
use crate::remote_bridge::{HarnessRemoteCommandHandler, RemoteBridgeServer, SharedHarnessMode};
use crate::run_state::{ConversationRunState, ConversationRunStates};
use crate::session_recovery::recover_session;
use crate::session_store::ensure_session_schema_supported;
use crate::subagent::{
    SessionWorkspaceOverrides, SubagentApprovalBroker, SubagentExecutionResult,
    SubagentLiveSubscription, SubagentNode, SubagentSpawnRequest, SubagentWorktreeDiff,
    SubagentWorktreeMergeResult,
};
use crate::terminal::LiliaPtyTerminalService;
use crate::trajectory::LiliaTrajectoryView;
use crate::waiting_approval::{ApprovalAnswer, PendingApproval};

#[derive(Debug, Error)]
pub enum HarnessError {
    #[error("storage error: {0}")]
    Storage(#[from] lilia_contracts::ProductError),
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(transparent)]
    HomeWriter(#[from] HomeWriterError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{name}没有保存成功，请重试")]
    NotSaved {
        name: &'static str,
        source: std::io::Error,
    },
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("profile compile error: {0}")]
    Profile(String),
    #[error("mutsuki runtime error: {0}")]
    Runtime(String),
    #[error("session persistence error: {0}")]
    Persistence(String),
    #[error("agent error: {0}")]
    Agent(String),
    #[error("agent turn cancelled: {reason}")]
    Cancelled {
        reason: String,
        partial_output: Option<String>,
    },
    #[error("creator plugin error: {0}")]
    Creator(#[from] lilia_plugin_creator::CreatorError),
    #[error("browser plugin error: {0}")]
    Browser(#[from] lilia_plugin_browser::BrowserError),
    #[error("remote plugin error: {0}")]
    Remote(#[from] lilia_plugin_remote::RemoteError),
    #[error("mcp plugin error: {0}")]
    Mcp(#[from] lilia_plugin_mcp::McpError),
    #[error("web plugin error: {0}")]
    Web(#[from] lilia_plugin_web::WebError),
    #[error("extensions plugin error: {0}")]
    Extensions(#[from] lilia_plugin_extensions::ExtensionsError),
    #[error(transparent)]
    Coding(#[from] lilia_plugin_coding::CodingError),
    /// The message is in the conversation, but the next answers do not know it.
    #[error("{0}")]
    MessageRefused(Box<HarnessError>),
    /// The answers to replace are not the ones that the user saw.
    #[error("对话已有变化，请再试一次")]
    AnswersChanged,
    /// Why files are not restored, in words for the user.
    #[error("{0}")]
    Restore(String),
    /// This file was to be restored anyway and has changed since the preview.
    #[error("`{0}` 在预览之后又有改动，没有还原任何文件")]
    RestoreOutdated(String),
    #[error("{}", .0.user_message())]
    SubagentStays(SubagentContinueRefusal),
    /// Someone else was faster, or the question is gone.
    #[error("这个请求已经处理过了")]
    AlreadyAnswered,
    /// A new message, while a turn of the conversation waits for the user.
    #[error("请先答复等待中的请求")]
    AnswerFirst,
    /// A message that is sent again has another text than before.
    #[error("这条消息已经以其他内容发送过")]
    MessageIdInUse,
    #[error("请先答复等待中的请求，再压缩上下文")]
    AnswerBeforeCompacting,
    #[error("会话已经开始，不能再更改工作位置")]
    WorkspaceFixed,
    #[error("无法识别该对话的工作目录，暂时不能继续对话，请升级 LiliaCode 后再试")]
    WorkspaceUnreadable,
    #[error("会话没有独立工作树")]
    NoWorktree,
    #[error("独立工作树的目录已不存在或不再属于仓库：{0}")]
    WorktreeMissing(String),
    #[error("独立工作树中还有未提交或未合入的内容")]
    WorktreeUnfinished,
    #[error("独立工作树的内容刚刚发生了变化，请重新确认")]
    WorktreeChanged,
    #[error("会话还有独立工作树，请先合入或删除工作树")]
    WorktreeInUse,
    #[error("会话正在运行，请先停止")]
    ConversationRunning,
    /// A session is stored but cannot be read. Nothing may take its place.
    #[error("这个会话的历史无法读取，数据没有被修改。")]
    HistoryUnreadable,
    /// SQLite found the session database itself damaged.
    #[error("会话数据库已损坏，无法读取这个会话。")]
    DatabaseDamaged,
}

impl From<SubagentContinueRefusal> for HarnessError {
    fn from(refusal: SubagentContinueRefusal) -> Self {
        Self::SubagentStays(refusal)
    }
}

impl HarnessError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled { .. })
    }

    /// Whether the log that was wanted will not be readable later either.
    pub(crate) fn is_log_lost(&self) -> bool {
        matches!(self, Self::HistoryUnreadable | Self::DatabaseDamaged)
    }

    /// Without what only says where it comes from.
    pub fn user_message(&self) -> String {
        match self {
            Self::Agent(message)
            | Self::Storage(
                lilia_contracts::ProductError::InvalidState { message }
                | lilia_contracts::ProductError::InvalidInput { message, .. },
            ) => message.clone(),
            Self::Storage(lilia_contracts::ProductError::NotFound { entity, .. }) => {
                let words = match entity.as_str() {
                    "workflow_run" => "这次运行已删除。",
                    "workflow" => "定时任务已删除。",
                    "project" => "项目已删除。",
                    "task" => "任务已删除。",
                    "conversation" => "会话已删除。",
                    _ => return self.to_string(),
                };
                words.to_owned()
            }
            Self::Storage(error) => error.to_string(),
            Self::MessageRefused(error) => error.user_message(),
            Self::Creator(error) => error.shown(),
            error => error.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiliaHarnessStatus {
    pub home_dir: String,
    pub product_db: String,
    pub active_mode: LiliaMode,
    pub profile_id: String,
    pub active_scope_count: usize,
    pub project_count: usize,
    pub task_count: usize,
}

#[derive(Clone)]
pub struct LiliaHarnessOptions {
    pub workspace_root: Option<PathBuf>,
    pub providers: Vec<LiliaProviderConfig>,
    pub default_provider_id: Option<String>,
    pub max_read_bytes: usize,
    pub browser_backend: Option<Arc<dyn BrowserBackend>>,
    pub browser_user_data_dir: Option<PathBuf>,
    pub web_plugin_config: Option<WebPluginConfig>,
    pub terminal_stream_listener: Option<TerminalStreamListener>,
    /// Used in place of the `gh` that is installed.
    pub github_cli: Option<PathBuf>,
}

impl Default for LiliaHarnessOptions {
    fn default() -> Self {
        Self {
            workspace_root: None,
            providers: Vec::new(),
            default_provider_id: None,
            max_read_bytes: DEFAULT_MAX_WORKSPACE_READ_BYTES,
            browser_backend: None,
            browser_user_data_dir: None,
            web_plugin_config: None,
            terminal_stream_listener: None,
            github_cli: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UserPluginLoadDiagnostic {
    pub plugin_id: String,
    pub stage: String,
    pub error: String,
}

/// Something that could not be recovered: a session, or without `session_id` a stored conversation
/// or the whole list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationRecoveryDiagnostic {
    pub session_id: Option<String>,
    pub error: String,
}

impl std::fmt::Display for ConversationRecoveryDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.session_id {
            Some(id) => write!(
                formatter,
                "session `{id}` was not recovered: {}",
                self.error
            ),
            None => write!(
                formatter,
                "conversations were not recovered: {}",
                self.error
            ),
        }
    }
}

/// Product Harness authority backed by Mutsuki `PluginScopeManager`, [`SqliteProductStore`], and [`LiliaAgentEngine`].
pub struct LiliaHarnessRuntime {
    paths: LiliaDataPaths,
    default_workspace_dir: PathBuf,
    product_store: Arc<SqliteProductStore>,
    product_service: Arc<ProductService>,
    scope_manager: PluginScopeManager,
    root_scope: ScopeId,
    active_mode: LiliaMode,
    active_spec: LiliaProfileSpec,
    active_profile: AgentRuntimeProfile,
    shared_mode: Arc<Mutex<SharedHarnessMode>>,
    active_workspace_fallback: Arc<Mutex<Option<PathBuf>>>,
    workspace_resolver: Arc<ConversationWorkspaceResolver>,
    engine: Arc<LiliaAgentEngine>,
    memory_service: Arc<MemoryService>,
    automation_service: Arc<AutomationService>,
    remote_manager: Arc<RemoteControlManager>,
    plugin_record: PluginRecord,
    user_plugin_load_diagnostics: Mutex<Vec<UserPluginLoadDiagnostic>>,
    conversation_recovery_diagnostics: Vec<ConversationRecoveryDiagnostic>,
    github_cli: Option<PathBuf>,
}

struct ConversationWorkspaceResolver {
    product_store: Arc<SqliteProductStore>,
    active_workspace_fallback: Arc<Mutex<Option<PathBuf>>>,
    subagent_parent_sessions: Arc<RwLock<HashMap<String, String>>>,
    session_workspace_overrides: SessionWorkspaceOverrides,
    static_fallback: Option<PathBuf>,
    max_read_bytes: usize,
}

impl ConversationWorkspaceResolver {
    fn register_session_workspace_override(&self, session_id: impl Into<String>, path: PathBuf) {
        self.session_workspace_overrides.register(session_id, path);
    }

    fn unregister_session_workspace_override(&self, session_id: &str) {
        self.session_workspace_overrides.unregister(session_id);
    }

    fn resolve_bound_conversation_session(
        &self,
        session_id: &str,
    ) -> Option<lilia_contracts::ConversationId> {
        let mut current = session_id.trim().to_owned();
        let mut visited = HashSet::new();
        for _ in 0..16 {
            if current.is_empty() || !visited.insert(current.clone()) {
                break;
            }
            if let Ok(Some(conversation_id)) =
                self.product_store.find_conversation_by_session(&current)
            {
                return Some(conversation_id);
            }
            let next = self
                .subagent_parent_sessions
                .read()
                .ok()
                .and_then(|guard| guard.get(&current).cloned());
            match next {
                Some(parent) => current = parent,
                None => break,
            }
        }
        None
    }
}

impl WorkspaceResolver for ConversationWorkspaceResolver {
    fn resolve_workspace(
        &self,
        session_id: Option<&str>,
    ) -> Result<WorkspaceSandbox, WorkspaceError> {
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(override_path) = self.session_workspace_overrides.resolve(sid) {
                return WorkspaceSandbox::with_max_read_bytes(&override_path, self.max_read_bytes);
            }
            if let Some(conversation_id) = self.resolve_bound_conversation_session(sid)
                && let Ok(conversation) = self.product_store.get_conversation(&conversation_id)
            {
                match load_workspace(&self.product_store, &conversation_id) {
                    Ok(ConversationWorkspace::ProjectDirectory) => {}
                    Ok(ConversationWorkspace::Worktree(worktree)) => {
                        open_worktree(&worktree).map_err(|_| WorkspaceError::Unbound)?;
                        return WorkspaceSandbox::with_max_read_bytes(
                            &worktree.directory,
                            self.max_read_bytes,
                        );
                    }
                    Ok(
                        ConversationWorkspace::PlannedWorktree { .. }
                        | ConversationWorkspace::Unreadable,
                    )
                    | Err(_) => {
                        return Err(WorkspaceError::Unbound);
                    }
                }
                if let Ok(project) = self.product_store.get_project(&conversation.project_id) {
                    let bound = project
                        .git_workspace
                        .as_ref()
                        .and_then(|git| git.worktree_path.as_deref().or(git.repository.as_deref()))
                        .or(project.workspace_path.as_deref())
                        .map(str::trim)
                        .filter(|p| !p.is_empty());
                    if let Some(path) = bound {
                        return WorkspaceSandbox::with_max_read_bytes(path, self.max_read_bytes);
                    }
                }
                if let Some(path) = self.static_fallback.as_ref() {
                    return WorkspaceSandbox::with_max_read_bytes(path, self.max_read_bytes);
                }
                return Err(WorkspaceError::Unbound);
            }
        }
        if let Ok(guard) = self.active_workspace_fallback.lock()
            && let Some(path) = guard.as_ref()
        {
            return WorkspaceSandbox::with_max_read_bytes(path, self.max_read_bytes);
        }
        if let Some(path) = self.static_fallback.as_ref() {
            return WorkspaceSandbox::with_max_read_bytes(path, self.max_read_bytes);
        }
        Err(WorkspaceError::Unbound)
    }
}

impl LiliaHarnessRuntime {
    /// Opens `LILIA_HOME`, initializes `product.db`, boots [`LiliaAgentEngine`] with `sessions.sqlite3`,
    /// and activates the initial Mutsuki plugin scope.
    ///
    /// The home stays owned until the runtime and everything handed out by it, such as a
    /// [`LiliaTurnExecutor`], is dropped.
    pub fn open(writer: HomeWriter, initial_mode: LiliaMode) -> Result<Self, HarnessError> {
        let browser_user_data_dir = Some(writer.paths().home().join("browser-profile"));
        Self::open_with_options(
            writer,
            initial_mode,
            LiliaHarnessOptions {
                browser_user_data_dir,
                ..LiliaHarnessOptions::default()
            },
        )
    }

    pub fn open_with_options(
        writer: HomeWriter,
        initial_mode: LiliaMode,
        options: LiliaHarnessOptions,
    ) -> Result<Self, HarnessError> {
        let paths = writer.paths().clone();
        let default_workspace_dir = options
            .workspace_root
            .clone()
            .unwrap_or_else(|| paths.default_workspace_dir());
        let product_store = Arc::new(open_product_store(&writer, &default_workspace_dir)?);
        let product_service = Arc::new(ProductService::new(Arc::clone(&product_store)));
        let plugins_dir = paths.home().join("plugins");
        let ptc_artifacts_dir = paths.product_artifacts_root().join("ptc");
        let browser_artifacts_dir = paths.product_artifacts_root().join("browser");
        let remote_dir = paths.home().join("remote");
        std::fs::create_dir_all(&plugins_dir)?;
        std::fs::create_dir_all(&ptc_artifacts_dir)?;
        std::fs::create_dir_all(&browser_artifacts_dir)?;
        std::fs::create_dir_all(&remote_dir)?;

        let remote_manager = Arc::new(RemoteControlManager::open_in_dir(&remote_dir)?);
        let scope_manager = PluginScopeManager::new();
        let root_scope = scope_manager
            .scope_builder("lilia.harness.root", 1, PluginLifetime::Application)
            .activate_blocking(Duration::from_secs(5))
            .map_err(|err| HarnessError::Runtime(format!("{err:?}")))?;

        let all_specs = load_all_profile_specs(&paths)?;
        let active_spec = all_specs
            .iter()
            .find(|spec| spec.mode == initial_mode)
            .cloned()
            .unwrap_or_else(|| LiliaProfileSpec::default_for_mode(initial_mode));
        let active_profile = active_spec
            .compile_agent_profile()
            .map_err(|err| HarnessError::Profile(err.message))?;
        let custom_profiles = read_custom_profiles(&paths)?;
        let mut compiled_profiles = Vec::with_capacity(all_specs.len() + custom_profiles.len());
        for spec in &all_specs {
            compiled_profiles.push(
                spec.compile_agent_profile()
                    .map_err(|err| HarnessError::Profile(err.message))?,
            );
        }
        for custom in &custom_profiles {
            compiled_profiles.push(
                custom
                    .spec
                    .compile_agent_profile()
                    .map_err(|err| HarnessError::Profile(err.message))?,
            );
        }

        let mut providers = options.providers;
        if providers.is_empty() {
            for profile in load_provider_profiles(&paths)? {
                if let Ok(Some(cfg)) = profile_to_provider_config(&profile) {
                    providers.push(cfg);
                }
            }
        }

        let active_workspace_fallback = Arc::new(Mutex::new(options.workspace_root.clone()));
        let subagent_parent_sessions = Arc::new(RwLock::new(HashMap::new()));
        let session_workspace_overrides = SessionWorkspaceOverrides::new();
        let conversation_workspace_resolver = Arc::new(ConversationWorkspaceResolver {
            product_store: Arc::clone(&product_store),
            active_workspace_fallback: Arc::clone(&active_workspace_fallback),
            subagent_parent_sessions: Arc::clone(&subagent_parent_sessions),
            session_workspace_overrides: session_workspace_overrides.clone(),
            static_fallback: options.workspace_root.clone(),
            max_read_bytes: options.max_read_bytes,
        });
        let workspace_resolver: Arc<dyn WorkspaceResolver> =
            Arc::clone(&conversation_workspace_resolver) as Arc<dyn WorkspaceResolver>;

        let memory_service = Arc::new(MemoryService::new(Arc::clone(&product_service)));
        let automation_service = Arc::new(AutomationService::new(Arc::clone(&product_store)));

        let shared_mode = Arc::new(Mutex::new(SharedHarnessMode {
            active_mode: initial_mode,
            profile_id: active_profile.profile_id.clone(),
            default_permission_mode: LiliaPermissionMode::from_agent_mode(
                initial_mode.capabilities().default_permission_mode,
            ),
        }));
        let mode_resolver_shared = Arc::clone(&shared_mode);
        let fallback_mode_name = initial_mode.as_str().to_owned();

        let mut engine_cfg = LiliaAgentEngineConfig::new(&writer);
        engine_cfg.lilia_home = Some(paths.home().to_path_buf());
        engine_cfg.user_home = paths.user_home().map(Path::to_path_buf);
        engine_cfg.workspace_root = options.workspace_root;
        engine_cfg.workspace_resolver = Some(workspace_resolver);
        engine_cfg.plugins_root = Some(plugins_dir);
        engine_cfg.ptc_artifacts_dir = Some(ptc_artifacts_dir);
        engine_cfg.browser_artifacts_dir = Some(browser_artifacts_dir);
        engine_cfg.browser_user_data_dir = options.browser_user_data_dir;
        engine_cfg.browser_backend = options.browser_backend;
        engine_cfg.web_plugin_config = options.web_plugin_config;
        engine_cfg.product_store = Some(Arc::clone(&product_store));
        engine_cfg.product_service = Some(Arc::clone(&product_service));
        engine_cfg.memory_service = Some(Arc::clone(&memory_service));
        engine_cfg.terminal_stream_listener = options.terminal_stream_listener;
        engine_cfg.subagent_parent_sessions = Some(subagent_parent_sessions);
        engine_cfg.session_workspace_overrides = Some(session_workspace_overrides);
        engine_cfg.active_mode = initial_mode;
        engine_cfg.active_mode_resolver = Some(Arc::new(move || {
            mode_resolver_shared
                .lock()
                .map(|g| g.active_mode.as_str().to_owned())
                .unwrap_or_else(|_| fallback_mode_name.clone())
        }));
        engine_cfg.scope_manager = Some(scope_manager.clone());
        engine_cfg.root_scope = Some(root_scope.clone());
        engine_cfg.max_read_bytes = options.max_read_bytes;
        engine_cfg.profiles = compiled_profiles;
        engine_cfg.default_model = Some(active_spec.model_id.clone());
        engine_cfg.providers = providers;
        engine_cfg.default_provider_id = options.default_provider_id;
        engine_cfg.turn_timeout = Duration::from_secs(DEFAULT_TURN_TIMEOUT_SECS);
        let engine = Arc::new(LiliaAgentEngine::boot(engine_cfg)?);
        for profile in load_provider_profiles(&paths)? {
            engine.set_provider_fallback(&profile.id, profile.fallback_provider_id.as_deref());
        }
        for spec in &all_specs {
            engine.set_profile_spec_settings(spec);
        }
        for custom in &custom_profiles {
            engine.set_profile_spec_settings(&custom.spec);
        }
        if let Some(perm) = active_spec.default_permission_mode
            && let Ok(mut guard) = shared_mode.lock()
        {
            guard.default_permission_mode = perm;
        }

        let mut runtime = Self {
            paths,
            default_workspace_dir,
            product_store,
            product_service,
            scope_manager,
            root_scope,
            active_mode: initial_mode,
            active_spec,
            active_profile,
            shared_mode,
            active_workspace_fallback,
            workspace_resolver: conversation_workspace_resolver,
            engine,
            memory_service,
            automation_service,
            remote_manager,
            plugin_record: PluginRecord::new(&writer),
            user_plugin_load_diagnostics: Mutex::new(Vec::new()),
            conversation_recovery_diagnostics: Vec::new(),
            github_cli: options.github_cli,
        };
        // A host without a fixed directory names one later.
        if runtime.active_workspace_dir().is_some() {
            runtime.reconcile_workspace_servers();
        }
        let mut boot_diagnostics = Vec::new();
        let creator_config = runtime.creator_config();
        let taken_in = runtime.take_in_earlier_plugins();
        let readable = runtime.plugin_record.check();
        if let Err(err) = taken_in.and(readable.map_err(Into::into)) {
            boot_diagnostics.push(UserPluginLoadDiagnostic {
                plugin_id: "*".to_owned(),
                stage: "record".to_owned(),
                error: err.to_string(),
            });
        }
        match runtime.list_user_plugins() {
            Ok(installed_plugins) => {
                for plugin in installed_plugins {
                    if !plugin.valid {
                        boot_diagnostics.push(UserPluginLoadDiagnostic {
                            plugin_id: plugin.plugin_id,
                            stage: "validate".to_owned(),
                            error: if plugin.errors.is_empty() {
                                "plugin validation failed".to_owned()
                            } else {
                                plugin.errors.join("; ")
                            },
                        });
                        continue;
                    }
                    if plugin.disabled || plugin.consent != PluginConsent::Allowed {
                        continue;
                    }
                    let plugin_dir = runtime.plugins_dir().join(&plugin.plugin_id);
                    let manifest = match lilia_plugin_creator::read_plugin_manifest(
                        &runtime.plugins_dir(),
                        &plugin.plugin_id,
                    ) {
                        Ok(manifest) => manifest,
                        Err(err) => {
                            boot_diagnostics.push(UserPluginLoadDiagnostic {
                                plugin_id: plugin.plugin_id,
                                stage: "manifest_read".to_owned(),
                                error: err.to_string(),
                            });
                            continue;
                        }
                    };
                    if lilia_plugin_creator::process_runtime::resolve_plugin_entrypoint(
                        &plugin_dir,
                        &manifest,
                    )
                    .is_some()
                        && let Err(err) = creator_reload_user_plugin_live(
                            &creator_config,
                            &plugin.plugin_id,
                            &ReloadOptions::default(),
                        )
                    {
                        boot_diagnostics.push(UserPluginLoadDiagnostic {
                            plugin_id: plugin.plugin_id,
                            stage: "load".to_owned(),
                            error: err.to_string(),
                        });
                    }
                }
            }
            Err(err) => {
                boot_diagnostics.push(UserPluginLoadDiagnostic {
                    plugin_id: "*".to_owned(),
                    stage: "list".to_owned(),
                    error: err.to_string(),
                });
            }
        }
        if let Ok(mut guard) = runtime.user_plugin_load_diagnostics.lock() {
            *guard = boot_diagnostics;
        }
        let _ = runtime.sync_mcp_tools_into_profiles();
        runtime.conversation_recovery_diagnostics = runtime.recover_conversations()?;
        runtime.continue_runs_after_answers();
        Ok(runtime)
    }

    /// Lets a run go on, on a thread of its own, once the user answered what its step waited for.
    fn continue_runs_after_answers(&self) {
        let engine = Arc::downgrade(&self.engine);
        let product_store = Arc::clone(&self.product_store);
        let product_service = Arc::clone(&self.product_service);
        let shared_mode = Arc::clone(&self.shared_mode);
        let automation_service = Arc::clone(&self.automation_service);
        let home = self.paths.home().to_path_buf();
        let executor = move || {
            let engine = engine.upgrade()?;
            Some(LiliaTurnExecutor {
                product_store: Arc::clone(&product_store),
                product_service: Arc::clone(&product_service),
                since: engine.conversation_stops().mark(),
                engine,
                shared_mode: Arc::clone(&shared_mode),
                automation_service: Arc::clone(&automation_service),
                home: home.clone(),
            })
        };
        let of_recovered = executor.clone();
        self.engine.on_recovered(Arc::new(move |conversation| {
            of_recovered().map_or(Ok(()), |executor| {
                let service = &executor.automation_service;
                service.settle_missed(conversation, &executor)
            })
        }));
        self.automation_service
            .watch_conversations(self.engine.run_states());
        let product_store = Arc::clone(&self.product_store);
        let automation_service = Arc::clone(&self.automation_service);
        let on_settled = move |conversation: &ConversationId| {
            let _ = automation_service.conversation_is_free(conversation);
            let waits = product_store
                .active_run_in_conversation(conversation)
                .is_ok_and(|run| {
                    let last = run.as_ref().and_then(|run| run.steps.last());
                    last.is_some_and(|step| step.waits_for == Some(StepWait::Answer))
                });
            let Some(executor) = waits.then(&executor).flatten() else {
                return;
            };
            let conversation = conversation.clone();
            // What fails here is found again when the program starts.
            let _ = std::thread::Builder::new()
                .name("lilia-workflow-run".into())
                .spawn(move || {
                    let service = &executor.automation_service;
                    let _ = service.go_on_after_answer(&conversation, &executor);
                });
        };
        self.engine.run_states().on_settled(Arc::new(on_settled));
        let service = Arc::clone(&self.automation_service);
        self.engine.on_spent(Arc::new(move |conversation, usd| {
            if let Ok(conversation) = ConversationId::new(conversation) {
                // It is recorded again when the step ends.
                let _ = service.note_spent(&conversation, (usd * 1e6).round() as u64);
            }
        }));
    }

    /// Returns diagnostics collected while discovering, validating, or loading user plugins on boot.
    pub fn user_plugin_load_diagnostics(&self) -> Vec<UserPluginLoadDiagnostic> {
        self.user_plugin_load_diagnostics
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// The conversations whose history could not be read when it was last wanted.
    pub fn unreadable_conversations(&self) -> Vec<ConversationId> {
        let sessions = self.engine.persistence().unreadable_sessions();
        let bridge = self.conversation_bridge();
        let conversations = sessions.into_iter().filter_map(|session| {
            let id = self.product_store.find_conversation_by_session(&session);
            // Not one that this session belonged to before.
            let id = id.ok().flatten()?;
            (bridge.bound_session(&id).ok()? == Some(session)).then_some(id)
        });
        conversations.collect()
    }

    /// Fills the run states from the session logs, and remembers which conversations an unexpected
    /// exit cut off until the user continues them. A conversation that cannot be recovered does not
    /// keep the others from opening.
    fn recover_conversations(&self) -> Result<Vec<ConversationRecoveryDiagnostic>, HarnessError> {
        let mut diagnostics = Vec::new();
        let mut report = |session_id: Option<&str>, error: String| {
            diagnostics.push(ConversationRecoveryDiagnostic {
                session_id: session_id.map(str::to_owned),
                error,
            });
        };
        let scan = self.engine.scan_sessions()?;
        for (session_id, error) in &scan.failed {
            let conversation_id = self.product_store.find_conversation_by_session(session_id);
            // One that was deleted, or a subagent: that one keeps its parent waiting below.
            if let Ok(None) = conversation_id {
                continue;
            }
            report(Some(session_id), error.to_string());
            // Without a state it would count as one in which nothing was said yet.
            if let Ok(Some(conversation_id)) = conversation_id {
                let failed = Some(ConversationRunState::Failed);
                self.engine.run_states().settle(&conversation_id, failed);
            }
            if !matches!(error, HarnessError::HistoryUnreadable) {
                let mut missed = self.engine.missed_at_startup();
                missed.sessions.insert(session_id.clone());
            }
        }
        for session in &scan.sessions {
            recover_session(&self.engine, self.product_store.as_ref(), session, |err| {
                report(Some(&session.session_id), err.to_string());
            });
        }
        let subagents = self.engine.subagent_manager();
        let waiting = subagents.waiting_for_logs(&scan);
        self.engine.missed_at_startup().subagents = waiting;
        if let Err(err) = subagents.settle_after_restart(&scan, None) {
            report(None, err.to_string());
        }
        match self.product_store.list_unreadable_conversations() {
            Ok(unreadable) => {
                for row in unreadable {
                    report(None, format!("conversation `{}`: {}", row.id, row.error));
                }
            }
            Err(err) => report(None, err.to_string()),
        }
        match self.product_store.list_conversations() {
            Ok(conversations) => {
                for conversation in conversations
                    .iter()
                    .filter(|conversation| conversation.interrupted_at.is_some())
                {
                    self.engine
                        .run_states()
                        .settle(&conversation.id, Some(ConversationRunState::Failed));
                }
            }
            Err(err) => report(None, err.to_string()),
        }
        for err in self.automation_service.recover(&self.turn_executor()) {
            report(None, err.to_string());
        }
        Ok(diagnostics)
    }

    /// What went wrong while the conversations were recovered at startup.
    pub fn conversation_recovery_diagnostics(&self) -> &[ConversationRecoveryDiagnostic] {
        &self.conversation_recovery_diagnostics
    }

    /// Conversations that an unexpected exit cut off and nobody continued since.
    pub fn list_interrupted_conversations(&self) -> Result<Vec<ProductConversation>, HarnessError> {
        let mut conversations = self.product_store.list_conversations()?;
        conversations
            .retain(|conversation| conversation.interrupted_at.is_some() && !conversation.archived);
        Ok(conversations)
    }

    pub fn run_states(&self) -> &Arc<ConversationRunStates> {
        self.engine.run_states()
    }

    pub fn set_active_workspace_root(&self, path: Option<PathBuf>) {
        self.set_window_workspace(WindowWorkspace {
            window: 0,
            project: path.clone(),
            directory: path,
        });
    }

    pub fn set_window_workspace(&self, workspace: WindowWorkspace) {
        self.switch_window_workspace(workspace.clone());
        self.engine.reconcile_servers(&workspace);
    }

    /// Records what a window shows, which makes it the one whose settings and MCP servers are
    /// managed; returns whether [`LiliaAgentEngine::reconcile_servers`] is due.
    pub fn switch_window_workspace(&self, workspace: WindowWorkspace) -> bool {
        let changed = self.engine.mcp().show(&workspace);
        if let Ok(mut root) = self.active_workspace_fallback.lock() {
            *root = workspace.project;
        }
        changed
    }

    /// Ends the MCP servers only this window used.
    pub fn close_window_workspace(&self, window: u64) {
        self.engine.mcp().close_window(window);
    }

    /// Brings the MCP servers of the window used last in line with their configuration.
    pub fn reconcile_workspace_servers(&self) {
        let workspace = self.engine.mcp().current_window();
        self.engine.mcp().show(&workspace);
        self.engine.reconcile_servers(&workspace);
    }

    pub fn register_session_workspace_override(
        &self,
        session_id: impl Into<String>,
        path: PathBuf,
    ) {
        self.workspace_resolver
            .register_session_workspace_override(session_id, path);
    }

    pub fn unregister_session_workspace_override(&self, session_id: &str) {
        self.workspace_resolver
            .unregister_session_workspace_override(session_id);
    }

    /// Acquires the writer of `home` and opens it with default options.
    pub fn open_in_dir(home: &Path, initial_mode: LiliaMode) -> Result<Self, HarnessError> {
        Self::open_with_options(
            HomeWriter::acquire(&LiliaDataPaths::from_home(home), WriterRole::Command)?,
            initial_mode,
            LiliaHarnessOptions::default(),
        )
    }

    pub fn paths(&self) -> &LiliaDataPaths {
        &self.paths
    }

    pub fn default_workspace_dir(&self) -> &Path {
        &self.default_workspace_dir
    }

    pub fn ensure_default_workspace_project(&self) -> Result<Project, HarnessError> {
        let ws = self.default_workspace_dir.display().to_string();
        Ok(self
            .product_store
            .ensure_default_workspace_project(Some(&ws))?)
    }

    pub fn product_store(&self) -> &SqliteProductStore {
        &self.product_store
    }

    /// The only instance for this home: its subscribers hear about the commands given to it and no
    /// others.
    pub fn product_service(&self) -> &Arc<ProductService> {
        &self.product_service
    }

    pub(crate) fn shared_product_store(&self) -> Arc<SqliteProductStore> {
        Arc::clone(&self.product_store)
    }

    pub(crate) fn github_cli(&self) -> Option<PathBuf> {
        self.github_cli.clone()
    }

    pub fn shared_engine(&self) -> Arc<LiliaAgentEngine> {
        Arc::clone(&self.engine)
    }

    pub fn engine(&self) -> &LiliaAgentEngine {
        &self.engine
    }

    pub fn scope_manager(&self) -> &PluginScopeManager {
        &self.scope_manager
    }

    pub fn root_scope(&self) -> &ScopeId {
        &self.root_scope
    }

    pub fn active_mode(&self) -> LiliaMode {
        self.shared_mode
            .lock()
            .map(|guard| guard.active_mode)
            .unwrap_or(self.active_mode)
    }

    pub fn capabilities(&self) -> LiliaModeCapabilities {
        self.active_mode().capabilities()
    }

    pub fn active_profile_spec(&self) -> &LiliaProfileSpec {
        &self.active_spec
    }

    pub fn active_profile(&self) -> &AgentRuntimeProfile {
        &self.active_profile
    }

    pub fn switch_mode(&mut self, mode: LiliaMode) -> Result<(), HarnessError> {
        let spec = load_profile_spec(&self.paths, mode)?;
        let mcp_tools = self.engine.register_mcp_tool_descriptors()?;
        let user_plugin_tools = self.engine.loaded_user_plugin_tool_names();
        let compiled = spec
            .compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_plugin_tools)
            .map_err(|err| HarnessError::Profile(err.message))?;
        self.engine.set_profile_spec_settings(&spec);
        self.engine.configure_profile(&compiled)?;
        self.active_mode = mode;
        let effective_default_perm = spec.default_permission_mode.unwrap_or_else(|| {
            LiliaPermissionMode::from_agent_mode(mode.capabilities().default_permission_mode)
        });
        self.active_spec = spec;
        if let Ok(mut guard) = self.shared_mode.lock() {
            guard.active_mode = mode;
            guard.profile_id = compiled.profile_id.clone();
            guard.default_permission_mode = effective_default_perm;
        }
        self.active_profile = compiled;
        if mode == LiliaMode::Minimal {
            self.engine.suspend_idle_subsystems_for_minimal();
        }
        Ok(())
    }

    pub fn save_profile_override(
        &mut self,
        spec: LiliaProfileSpec,
    ) -> Result<PathBuf, HarnessError> {
        let path = save_profile_spec(&self.paths, &spec)?;
        let mcp_tools = self.engine.register_mcp_tool_descriptors()?;
        let user_plugin_tools = self.engine.loaded_user_plugin_tool_names();
        let compiled = spec
            .compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_plugin_tools)
            .map_err(|err| HarnessError::Profile(err.message))?;
        self.engine.set_profile_spec_settings(&spec);
        self.engine.configure_profile(&compiled)?;
        if spec.mode == self.active_mode() {
            let effective_default_perm = spec.default_permission_mode.unwrap_or_else(|| {
                LiliaPermissionMode::from_agent_mode(
                    spec.mode.capabilities().default_permission_mode,
                )
            });
            self.active_spec = spec;
            if let Ok(mut guard) = self.shared_mode.lock() {
                guard.profile_id = compiled.profile_id.clone();
                guard.default_permission_mode = effective_default_perm;
            }
            self.active_profile = compiled;
        }
        Ok(path)
    }

    // --- Custom Profiles ---

    pub fn list_custom_profiles(&self) -> Result<Vec<NamedCustomProfile>, HarnessError> {
        read_custom_profiles(&self.paths)
    }

    pub fn load_custom_profile(&self, name: &str) -> Result<LiliaProfileSpec, HarnessError> {
        read_custom_profile(&self.paths, name)
    }

    pub fn save_custom_profile(
        &self,
        name: &str,
        spec: &LiliaProfileSpec,
    ) -> Result<PathBuf, HarnessError> {
        let path = write_custom_profile(&self.paths, name, spec)?;
        let loaded = read_custom_profile(&self.paths, name)?;
        let mcp_tools = self.engine.register_mcp_tool_descriptors()?;
        let user_plugin_tools = self.engine.loaded_user_plugin_tool_names();
        let compiled = loaded
            .compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_plugin_tools)
            .map_err(|err| HarnessError::Profile(err.message))?;
        self.engine.set_profile_spec_settings(&loaded);
        self.engine.configure_profile(&compiled)?;
        Ok(path)
    }

    pub fn delete_custom_profile(&mut self, name: &str) -> Result<bool, HarnessError> {
        let prior_profile_id = read_custom_profile(&self.paths, name)
            .ok()
            .map(|spec| spec.profile_id);
        let removed = remove_custom_profile(&self.paths, name)?;
        if removed && let Some(deleted_id) = prior_profile_id {
            let was_active = self.active_profile.profile_id == deleted_id
                || self
                    .shared_mode
                    .lock()
                    .map(|guard| guard.profile_id == deleted_id)
                    .unwrap_or(false);
            if was_active {
                let spec = load_profile_spec(&self.paths, LiliaMode::Standard)?;
                let mcp_tools = self.engine.register_mcp_tool_descriptors()?;
                let user_plugin_tools = self.engine.loaded_user_plugin_tool_names();
                let compiled = spec
                    .compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_plugin_tools)
                    .map_err(|err| HarnessError::Profile(err.message))?;
                self.engine.set_profile_spec_settings(&spec);
                self.engine.configure_profile(&compiled)?;
                let effective_default_perm = spec.default_permission_mode.unwrap_or_else(|| {
                    LiliaPermissionMode::from_agent_mode(
                        LiliaMode::Standard.capabilities().default_permission_mode,
                    )
                });
                if let Ok(mut guard) = self.shared_mode.lock() {
                    guard.active_mode = LiliaMode::Standard;
                    guard.profile_id = compiled.profile_id.clone();
                    guard.default_permission_mode = effective_default_perm;
                }
                self.active_mode = LiliaMode::Standard;
                self.active_spec = spec;
                self.active_profile = compiled;
            }
        }
        Ok(removed)
    }

    /// Loads, compiles, configures, and activates a named custom profile on the live engine.
    pub fn activate_custom_profile(
        &mut self,
        name: &str,
    ) -> Result<LiliaProfileSpec, HarnessError> {
        let spec = read_custom_profile(&self.paths, name)?;
        let mcp_tools = self.engine.register_mcp_tool_descriptors()?;
        let user_plugin_tools = self.engine.loaded_user_plugin_tool_names();
        let compiled = spec
            .compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_plugin_tools)
            .map_err(|err| HarnessError::Profile(err.message))?;
        self.engine.set_profile_spec_settings(&spec);
        self.engine.configure_profile(&compiled)?;
        self.active_mode = spec.mode;
        let effective_default_perm = spec.default_permission_mode.unwrap_or_else(|| {
            LiliaPermissionMode::from_agent_mode(spec.mode.capabilities().default_permission_mode)
        });
        self.active_spec = spec.clone();
        if let Ok(mut guard) = self.shared_mode.lock() {
            guard.active_mode = spec.mode;
            guard.profile_id = compiled.profile_id.clone();
            guard.default_permission_mode = effective_default_perm;
        }
        self.active_profile = compiled;
        Ok(spec)
    }

    pub(crate) fn sync_mcp_tools_into_profiles(&self) -> Result<Vec<String>, HarnessError> {
        let mcp_tools = self.engine.register_mcp_tool_descriptors()?;
        let user_plugin_tools = self.engine.loaded_user_plugin_tool_names();
        for spec in load_all_profile_specs(&self.paths)? {
            let compiled = spec
                .compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_plugin_tools)
                .map_err(|err| HarnessError::Profile(err.message))?;
            self.engine.set_profile_spec_settings(&spec);
            self.engine.configure_profile(&compiled)?;
        }
        for custom in read_custom_profiles(&self.paths)? {
            let compiled = custom
                .spec
                .compile_agent_profile_with_dynamic_tools(&mcp_tools, &user_plugin_tools)
                .map_err(|err| HarnessError::Profile(err.message))?;
            self.engine.set_profile_spec_settings(&custom.spec);
            self.engine.configure_profile(&compiled)?;
        }
        Ok(mcp_tools)
    }

    fn active_workspace_dir(&self) -> Option<PathBuf> {
        self.active_workspace_fallback
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    // --- MCP Servers ---

    /// The MCP servers and hooks of what a window shows, to look at or change them.
    pub fn settings_of(&self, workspace: &WindowWorkspace) -> DirectorySettings<'_> {
        DirectorySettings::new(self, workspace)
    }

    /// Those of the window used last.
    pub fn window_settings(&self) -> DirectorySettings<'_> {
        self.settings_of(&self.engine.mcp().current_window())
    }

    /// The open forms of the MCP servers in all directories.
    pub fn pending_mcp_elicitations(&self) -> Vec<McpElicitationRequest> {
        self.engine
            .mcp()
            .all()
            .iter()
            .flat_map(|manager| manager.pending_elicitations())
            .collect()
    }

    /// The conversations whose calls may have caused `form`, or else all that use its servers.
    pub fn mcp_elicitation_conversations(
        &self,
        form: &McpElicitationRequest,
    ) -> Vec<lilia_contracts::ConversationId> {
        self.engine.mcp().conversations_of(form)
    }

    /// Answers a form of the server `server_name` in `directory`.
    pub fn respond_mcp_elicitation(
        &self,
        directory: Option<&Path>,
        server_name: &str,
        request_id: serde_json::Value,
        action: &str,
        content: Option<serde_json::Value>,
    ) -> Result<(), HarnessError> {
        self.engine
            .mcp()
            .asking(directory)
            .ok_or_else(|| McpError::ServerNotConnected(server_name.to_owned()))?
            .respond_elicitation(server_name, request_id, action, content)?;
        Ok(())
    }

    // --- Web Search ---

    pub fn load_web_search_config(&self) -> Result<WebSearchConfig, HarnessError> {
        Ok(load_web_search_cfg(&self.paths)?)
    }

    pub fn has_web_search_api_key(&self, config: &WebSearchConfig) -> bool {
        config
            .credential_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .or_else(|| config.provider.default_credential_key())
            .is_some_and(has_search_api_key)
    }

    pub fn save_web_search_config(
        &self,
        mut config: WebSearchConfig,
        api_key: Option<&str>,
    ) -> Result<WebSearchConfig, HarnessError> {
        if config
            .credential_key
            .as_deref()
            .is_none_or(|k| k.trim().is_empty())
        {
            let existing = load_web_search_cfg(&self.paths).ok();
            config.credential_key = existing
                .filter(|prev| prev.provider == config.provider)
                .and_then(|prev| prev.credential_key)
                .or_else(|| config.provider.default_credential_key().map(str::to_owned));
        }
        if let Some(secret) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
            let key = config
                .credential_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("web.search.{}", config.provider.as_str()));
            store_search_api_key(&key, secret)?;
            config.credential_key = Some(key);
        }
        let saved = save_web_search_cfg(&self.paths, config)?;
        self.engine.update_web_search_config(saved.clone());
        Ok(saved)
    }

    // --- Skills ---

    pub fn discover_skills(&self) -> Result<SkillRegistry, HarnessError> {
        Ok(self.discover_skills_with_report()?.registry)
    }

    pub fn list_skills(&self) -> Result<Vec<SkillDescriptor>, HarnessError> {
        Ok(self.discover_skills()?.list().to_vec())
    }

    pub fn create_global_skill(
        &self,
        name: &str,
        description: &str,
        body: &str,
    ) -> Result<SkillDescriptor, HarnessError> {
        Ok(write_global_skill(
            self.paths.home(),
            name,
            description,
            body,
        )?)
    }

    pub fn delete_global_skill(&self, name: &str) -> Result<bool, HarnessError> {
        Ok(remove_global_skill(self.paths.home(), name)?)
    }

    pub fn create_workspace_skill(
        &self,
        name: &str,
        description: &str,
        body: &str,
    ) -> Result<SkillDescriptor, HarnessError> {
        let Some(workspace) = self.active_workspace_dir() else {
            return Err(HarnessError::Agent(
                "当前未绑定项目工作区，无法创建工作区技能".to_owned(),
            ));
        };
        Ok(write_global_skill(
            &workspace.join(".lilia"),
            name,
            description,
            body,
        )?)
    }

    pub fn delete_workspace_skill(&self, name: &str) -> Result<bool, HarnessError> {
        let Some(workspace) = self.active_workspace_dir() else {
            return Err(HarnessError::Agent(
                "当前未绑定项目工作区，无法删除工作区技能".to_owned(),
            ));
        };
        Ok(remove_global_skill(&workspace.join(".lilia"), name)?)
    }

    pub fn resolve_slash_skill(
        &self,
        input: &str,
    ) -> Result<Option<SlashSkillInvocation>, HarnessError> {
        Ok(self.discover_skills()?.resolve_slash_command(input))
    }

    pub fn discover_skills_with_report(&self) -> Result<SkillDiscoveryReport, HarnessError> {
        self.engine
            .discover_skills(self.active_workspace_dir().as_deref())
    }

    pub fn set_skill_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<SkillsConfig, HarnessError> {
        Ok(write_skill_enabled(self.paths.home(), name, enabled)?)
    }

    pub fn is_skill_enabled(&self, name: &str) -> Result<bool, HarnessError> {
        Ok(check_skill_enabled(Some(self.paths.home()), name)?)
    }

    // --- Commands of projects ---

    /// The enabled commands of a project that nobody answered for yet. They stay off until then.
    pub fn unanswered_project_commands(
        &self,
        workspace: &WindowWorkspace,
    ) -> Vec<ProjectCommandRequest> {
        project_commands::unanswered(self.paths.home(), workspace)
    }

    /// Records the answer for exactly these commands. Servers start when
    /// they are reconciled or a run needs them.
    pub fn answer_project_commands<'a>(
        &self,
        project: &Path,
        commands: impl IntoIterator<Item = &'a ProjectCommand>,
        allowed: bool,
    ) -> Result<(), HarnessError> {
        ProjectConsent::new(self.paths.home(), project)
            .record(commands, allowed)
            .map_err(|err| HarnessError::Agent(format!("无法保存选择：{err}")))
    }

    /// Whether language services may run in a project, or `None` as long as nobody answered. They
    /// stay off until then.
    pub fn code_hints(&self, project: &Path) -> Option<bool> {
        ProjectConsent::new(self.paths.home(), project).code_hints()
    }

    /// Services start when a file needs them. Turned off, those of the project and of its
    /// worktrees stop in the background.
    pub fn set_code_hints(&self, project: &Path, allowed: bool) -> Result<(), HarnessError> {
        ProjectConsent::new(self.paths.home(), project)
            .set_code_hints(allowed)
            .map_err(|err| HarnessError::Agent(format!("无法保存选择：{err}")))?;
        if !allowed {
            let lsp_manager = self.engine.lsp_manager();
            std::thread::spawn(move || lsp_manager.stop_refused());
        }
        Ok(())
    }

    pub fn import_claude_settings_hooks(
        &self,
        settings_path: &Path,
        scope: HookScope,
    ) -> Result<Vec<HookRule>, HarnessError> {
        Ok(parse_claude_settings_hooks(settings_path, scope)?)
    }

    pub fn conversation_bridge(&self) -> LiliaConversationBridge<'_> {
        let (profile_id, permission_mode) = self
            .shared_mode
            .lock()
            .map(|guard| (guard.profile_id.clone(), guard.default_permission_mode))
            .unwrap_or_else(|_| {
                (
                    self.active_profile.profile_id.clone(),
                    LiliaPermissionMode::from_agent_mode(
                        self.capabilities().default_permission_mode,
                    ),
                )
            });
        LiliaConversationBridge::new(
            self.product_store.as_ref(),
            self.engine.as_ref(),
            profile_id,
            permission_mode,
        )
    }

    pub fn global_lilia_permission_mode(&self) -> LiliaPermissionMode {
        let (profile_id, fallback) = self
            .shared_mode
            .lock()
            .map(|guard| (guard.profile_id.clone(), guard.default_permission_mode))
            .unwrap_or_else(|_| {
                (
                    self.active_profile.profile_id.clone(),
                    LiliaPermissionMode::from_agent_mode(
                        self.capabilities().default_permission_mode,
                    ),
                )
            });
        self.engine
            .effective_lilia_permission_mode(None, Some(&profile_id), fallback)
    }

    pub fn set_global_lilia_permission_mode(
        &self,
        mode: LiliaPermissionMode,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_global_lilia_permission_mode(mode)
    }

    pub fn default_reasoning_effort(&self) -> ReasoningEffort {
        self.engine
            .conversation_overrides()
            .default_reasoning_effort()
    }

    pub fn set_default_reasoning_effort(
        &self,
        effort: ReasoningEffort,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_default_reasoning_effort(effort)
    }

    pub fn turn_executor(&self) -> LiliaTurnExecutor {
        LiliaTurnExecutor {
            product_store: Arc::clone(&self.product_store),
            product_service: Arc::clone(&self.product_service),
            engine: Arc::clone(&self.engine),
            shared_mode: Arc::clone(&self.shared_mode),
            automation_service: Arc::clone(&self.automation_service),
            home: self.paths.home().to_path_buf(),
            since: self.engine.conversation_stops().mark(),
        }
    }

    pub fn create_project(
        &self,
        name: &str,
        workspace_path: Option<&str>,
    ) -> Result<Project, HarnessError> {
        self.conversation_bridge()
            .create_project(name, workspace_path)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, HarnessError> {
        self.conversation_bridge().list_projects()
    }

    pub fn create_conversation(
        &self,
        project_id: Option<&ProjectId>,
        title: &str,
    ) -> Result<ProductConversation, HarnessError> {
        self.conversation_bridge()
            .create_conversation(project_id, title)
    }

    pub fn list_conversations(&self) -> Result<Vec<ProductConversation>, HarnessError> {
        self.conversation_bridge().list_conversations()
    }

    pub fn ensure_conversation_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<AgentSession, HarnessError> {
        self.conversation_bridge()
            .ensure_conversation_session(conversation_id)
    }

    pub fn conversation_access_state(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ConversationAccessState, HarnessError> {
        self.conversation_bridge()
            .conversation_access_state(conversation_id)
    }

    pub fn run_conversation_prompt(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        self.prepare_conversation_workspace(conversation_id, prompt)?;
        self.conversation_bridge()
            .run_conversation_prompt(conversation_id, prompt)
    }

    pub fn run_conversation_prompt_with_parts(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.prepare_conversation_workspace(conversation_id, prompt)?;
        self.conversation_bridge()
            .run_conversation_prompt_with_parts(conversation_id, prompt, parts)
    }

    /// Like [`Self::run_conversation_prompt_with_parts`], and tells the agent what the user has open
    /// in the editor. `turn_id` names the message, see [`crate::new_turn_id`].
    pub fn run_conversation_prompt_with_editor(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        turn_id: String,
    ) -> Result<AgentRunResult, HarnessError> {
        self.prepare_conversation_workspace(conversation_id, prompt)?;
        self.conversation_bridge()
            .run_conversation_prompt_with_editor(conversation_id, prompt, parts, editor, turn_id)
    }

    pub fn run_prepared_turn(
        &self,
        prepared: PreparedConversationTurn,
    ) -> Result<AgentRunResult, HarnessError> {
        self.prepare_conversation_workspace(&prepared.conversation_id, &prepared.prompt)?;
        self.conversation_bridge().run_prepared_turn(prepared)
    }

    pub fn submit_conversation_approval(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .submit_conversation_approval(conversation_id, turn_id, decisions)
    }

    pub fn submit_conversation_approval_with_reasons(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
        rejection_reasons: HashMap<String, String>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .submit_conversation_approval_with_reasons(
                conversation_id,
                turn_id,
                decisions,
                rejection_reasons,
            )
    }

    pub fn answer_conversation_approvals(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        answers: Vec<ApprovalAnswer>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .answer_conversation_approvals(conversation_id, turn_id, answers)
    }

    pub fn conversation_pending_interactions(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<InteractionRequest>, HarnessError> {
        self.conversation_bridge()
            .conversation_pending_interactions(conversation_id)
    }

    pub fn submit_conversation_interaction(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        resolutions: Vec<InteractionResolution>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge().submit_conversation_interaction(
            conversation_id,
            turn_id,
            resolutions,
        )
    }

    pub fn is_conversation_plan_mode(&self, conversation_id: &ConversationId) -> bool {
        self.conversation_bridge()
            .is_conversation_plan_mode(conversation_id)
    }

    pub fn set_conversation_plan_mode(
        &self,
        conversation_id: &ConversationId,
        enabled: bool,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_plan_mode(conversation_id, enabled)
    }

    pub fn conversation_permission_mode(
        &self,
        conversation_id: &ConversationId,
    ) -> AgentPermissionMode {
        self.conversation_bridge()
            .conversation_permission_mode(conversation_id)
    }

    pub fn set_conversation_permission_mode(
        &self,
        conversation_id: &ConversationId,
        mode: AgentPermissionMode,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_permission_mode(conversation_id, mode)
    }

    pub fn conversation_lilia_permission_mode(
        &self,
        conversation_id: &ConversationId,
    ) -> LiliaPermissionMode {
        self.conversation_bridge()
            .conversation_lilia_permission_mode(conversation_id)
    }

    /// What the conversation may do no longer changes with the global mode.
    pub fn pin_conversation_permission_mode(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .pin_permission_mode(conversation_id)
    }

    pub fn set_conversation_lilia_permission_mode(
        &self,
        conversation_id: &ConversationId,
        mode: LiliaPermissionMode,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_lilia_permission_mode(conversation_id, mode)
    }

    pub fn list_permission_rules(&self) -> Vec<PermissionRule> {
        self.engine.permission_modes().list_rules()
    }

    pub fn upsert_permission_rule(&self, rule: PermissionRule) -> Result<(), HarnessError> {
        self.engine.permission_modes().upsert_rule(rule)
    }

    /// The lasting rule offered with an approval. Tools without one refuse it, see
    /// [`crate::grant_can_last`].
    pub fn add_permission_rule_from_approval(
        &self,
        rule: PermissionRule,
    ) -> Result<(), HarnessError> {
        self.engine.permission_modes().add_rule_from_approval(rule)
    }

    pub fn remove_permission_rule(&self, rule_id: &str) -> Result<bool, HarnessError> {
        self.engine.permission_modes().remove_rule(rule_id)
    }

    pub fn conversation_provider_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<String> {
        self.conversation_bridge()
            .conversation_provider_override(conversation_id)
    }

    pub fn set_conversation_provider_override(
        &self,
        conversation_id: &ConversationId,
        provider_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_provider_override(conversation_id, provider_id)
    }

    pub fn conversation_model_override(&self, conversation_id: &ConversationId) -> Option<String> {
        self.conversation_bridge()
            .conversation_model_override(conversation_id)
    }

    pub fn set_conversation_model_override(
        &self,
        conversation_id: &ConversationId,
        model: Option<&str>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_model_override(conversation_id, model)
    }

    pub fn conversation_mode_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<LiliaMode> {
        self.conversation_bridge()
            .conversation_mode_override(conversation_id)
    }

    pub fn set_conversation_mode_override(
        &self,
        conversation_id: &ConversationId,
        mode: Option<LiliaMode>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_mode_override(conversation_id, mode)
    }

    pub fn conversation_cost_limit_usd(&self, conversation_id: &ConversationId) -> Option<f64> {
        self.conversation_bridge()
            .conversation_cost_limit_usd(conversation_id)
    }

    pub fn set_conversation_cost_limit_usd(
        &self,
        conversation_id: &ConversationId,
        limit: Option<f64>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_cost_limit_usd(conversation_id, limit)
    }

    pub fn conversation_reasoning_effort(
        &self,
        conversation_id: &ConversationId,
    ) -> ReasoningEffort {
        self.conversation_bridge()
            .conversation_reasoning_effort(conversation_id)
    }

    pub fn set_conversation_reasoning_effort(
        &self,
        conversation_id: &ConversationId,
        effort: ReasoningEffort,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_reasoning_effort(conversation_id, effort)
    }

    pub fn conversation_temperature_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<f32> {
        self.conversation_bridge()
            .conversation_temperature_override(conversation_id)
    }

    pub fn set_conversation_temperature_override(
        &self,
        conversation_id: &ConversationId,
        temperature: Option<f32>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_temperature_override(conversation_id, temperature)
    }

    pub fn conversation_max_output_tokens_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<u32> {
        self.conversation_bridge()
            .conversation_max_output_tokens_override(conversation_id)
    }

    pub fn set_conversation_max_output_tokens_override(
        &self,
        conversation_id: &ConversationId,
        max_tokens: Option<u32>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_max_output_tokens_override(conversation_id, max_tokens)
    }

    pub fn conversation_thinking_budget_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<u64> {
        self.conversation_bridge()
            .conversation_thinking_budget_override(conversation_id)
    }

    pub fn set_conversation_thinking_budget_override(
        &self,
        conversation_id: &ConversationId,
        budget: Option<u64>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_thinking_budget_override(conversation_id, budget)
    }

    pub fn allow_tool_for_session(
        &self,
        conversation_id: &ConversationId,
        tool_name: &str,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .allow_tool_for_session(conversation_id, tool_name)
    }

    pub fn session_allowed_tools(&self, conversation_id: &ConversationId) -> Vec<String> {
        self.conversation_bridge()
            .session_allowed_tools(conversation_id)
    }

    pub fn clear_session_allowed_tools(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .clear_session_allowed_tools(conversation_id)
    }

    pub fn conversation_trajectory(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<LiliaTrajectoryView, HarnessError> {
        self.conversation_bridge()
            .conversation_trajectory(conversation_id)
    }

    pub fn global_usage_stats(&self) -> Result<crate::GlobalUsageStats, HarnessError> {
        let conversations = self.product_store.list_conversations()?;
        let projects: HashSet<_> = conversations.iter().map(|it| &it.project_id).collect();
        let mut overrides = HashMap::new();
        for project in projects {
            for (conversation, session) in self.product_store.sessions_in_project(project)? {
                let settings = self.engine.conversation_overrides();
                let model = settings.model_override(&conversation);
                let provider = settings.provider_override(&conversation);
                overrides.insert(session, (model, provider));
            }
        }
        self.engine
            .global_usage_stats_with_session_overrides(&overrides)
    }

    pub fn conversation_events(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<mutsuki_agent_contracts::AgentEventEnvelope>, HarnessError> {
        self.conversation_bridge()
            .conversation_events(conversation_id)
    }

    pub fn conversation_messages(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<AgentMessage>, HarnessError> {
        self.conversation_bridge()
            .conversation_messages(conversation_id)
    }

    /// Reads them from the database without keeping the session in memory.
    pub fn stored_conversation_messages(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<AgentMessage>, HarnessError> {
        self.product_store.get_conversation(conversation_id)?;
        let session = self.conversation_bridge().bound_session(conversation_id)?;
        session.map_or_else(
            || Ok(Vec::new()),
            |session| self.engine.persistence().messages(&session),
        )
    }

    pub fn conversation_timeline_projection(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<TimelineProjectionEvent>, HarnessError> {
        self.conversation_bridge()
            .conversation_timeline_projection(conversation_id)
    }

    pub fn prepare_file_attachment(
        &self,
        source_path: &Path,
    ) -> Result<PreparedChatAttachment, HarnessError> {
        prepare_file_attachment(self.paths.home(), source_path)
    }

    pub fn prepare_clipboard_image_attachment(
        &self,
        png_bytes: &[u8],
    ) -> Result<PreparedChatAttachment, HarnessError> {
        prepare_clipboard_image_attachment(self.paths.home(), png_bytes)
    }

    pub fn has_registered_provider(&self) -> bool {
        self.engine.has_registered_provider()
    }

    pub fn rename_project(
        &self,
        project_id: &ProjectId,
        new_name: &str,
    ) -> Result<Project, HarnessError> {
        self.conversation_bridge()
            .rename_project(project_id, new_name)
    }

    pub fn delete_project(&self, project_id: &ProjectId) -> Result<(), HarnessError> {
        let deleted = self.product_store.get_project(project_id)?;
        let conversations = self.product_store.list_conversations().unwrap_or_default();
        let worktrees: Vec<PathBuf> = conversations
            .into_iter()
            .filter(|conversation| conversation.project_id == *project_id)
            .filter_map(|conversation| match conversation.workspace {
                ConversationWorkspace::Worktree(worktree) => {
                    Path::new(&worktree.directory).canonicalize().ok()
                }
                _ => None,
            })
            .collect();
        self.conversation_bridge().delete_project(project_id)?;

        let consent = |project: &Project| {
            let directory = project_directory(project)?;
            Some(ProjectConsent::new(self.paths.home(), directory))
        };
        let projects = self.product_store.list_projects().unwrap_or_default();
        if let Some(deleted) = consent(&deleted)
            && !projects.iter().any(|project| {
                consent(project).is_some_and(|other| other.project() == deleted.project())
            })
        {
            // Another project that is opened there later is asked again. The project is gone
            // either way.
            let _ = deleted.forget_code_hints();
        }
        let lsp_manager = self.engine.lsp_manager();
        std::thread::spawn(move || {
            lsp_manager.stop_in(&worktrees);
            lsp_manager.stop_refused();
        });
        Ok(())
    }

    pub fn rename_conversation(
        &self,
        conversation_id: &ConversationId,
        new_title: &str,
    ) -> Result<ProductConversation, HarnessError> {
        self.conversation_bridge()
            .rename_conversation(conversation_id, new_title)
    }

    pub fn set_conversation_workspace(
        &self,
        id: &ConversationId,
        workspace: ConversationWorkspace,
        expected: ExpectedRevision,
    ) -> Result<ProductConversation, HarnessError> {
        self.conversation_bridge()
            .set_conversation_workspace(id, workspace, expected)
    }

    /// Fails for a conversation with a worktree, also a missing one; remove that first.
    pub fn delete_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<(), HarnessError> {
        if has_worktree(&self.product_store, conversation_id)? {
            return Err(HarnessError::WorktreeInUse);
        }
        self.conversation_bridge()
            .delete_conversation(conversation_id)
    }

    pub fn auto_title_conversation_if_default(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
    ) -> Result<Option<ProductConversation>, HarnessError> {
        self.conversation_bridge()
            .auto_title_conversation_if_default(conversation_id, prompt)
    }

    pub fn subscribe_session_stream(
        &self,
        session_id: &str,
    ) -> Result<SessionStreamHandle, HarnessError> {
        self.engine.subscribe_session_stream(session_id)
    }

    pub fn subscribe_conversation_stream(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ConversationStreamHandle, HarnessError> {
        self.conversation_bridge()
            .subscribe_conversation_stream(conversation_id)
    }

    pub fn summarize_messages_with_model_override(
        &self,
        profile_id: &str,
        prompt: &str,
        model_override: Option<&str>,
    ) -> Result<String, HarnessError> {
        self.engine
            .summarize_messages_with_model_override(profile_id, prompt, model_override)
    }

    pub fn interrupt_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<bool, HarnessError> {
        self.conversation_bridge()
            .interrupt_conversation(conversation_id)
    }

    pub fn prepare_regenerate_session(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: Option<usize>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.conversation_bridge()
            .prepare_regenerate_session(conversation_id, user_turn_index)
    }

    pub fn prepare_edit_session(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.conversation_bridge().prepare_edit_session(
            conversation_id,
            user_turn_index,
            new_prompt,
        )
    }

    pub fn prepare_edit_session_with_parts(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.conversation_bridge().prepare_edit_session_with_parts(
            conversation_id,
            user_turn_index,
            new_prompt,
            parts,
        )
    }

    pub fn regenerate_last_reply(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .regenerate_last_reply(conversation_id)
    }

    pub fn regenerate_from_user_turn(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .regenerate_from_user_turn(conversation_id, user_turn_index)
    }

    pub fn edit_and_resend_user_message(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge().edit_and_resend_user_message(
            conversation_id,
            user_turn_index,
            new_prompt,
        )
    }

    pub fn edit_and_resend_user_message_with_parts(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .edit_and_resend_user_message_with_parts(
                conversation_id,
                user_turn_index,
                new_prompt,
                parts,
            )
    }

    pub fn fork_conversation(
        &self,
        conversation_id: &ConversationId,
        at_user_turn_index: Option<usize>,
    ) -> Result<ProductConversation, HarnessError> {
        self.conversation_bridge()
            .fork_conversation(conversation_id, at_user_turn_index)
    }

    pub fn compact_conversation_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ContextCompactionReport, HarnessError> {
        self.conversation_bridge()
            .compact_conversation_session(conversation_id)
    }

    pub fn compact_conversation_session_with_options(
        &self,
        conversation_id: &ConversationId,
        options: ContextCompactionOptions,
    ) -> Result<ContextCompactionReport, HarnessError> {
        self.conversation_bridge()
            .compact_conversation_session_with_options(conversation_id, options)
    }

    pub fn conversation_pending_approvals(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<PendingApproval>, HarnessError> {
        self.conversation_bridge()
            .conversation_pending_approvals(conversation_id)
    }

    pub fn save_provider_profile(
        &self,
        profile: LiliaProviderProfile,
    ) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        self.save_provider_profile_with_secret(profile, None)
    }

    pub fn save_provider_profile_with_secret(
        &self,
        mut profile: LiliaProviderProfile,
        api_key: Option<&str>,
    ) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        let trimmed_secret = api_key.map(str::trim).filter(|value| !value.is_empty());
        if let Some(secret) = trimmed_secret {
            profile.credential_key =
                store_provider_secret_with_rotation(&profile.id, &profile.credential_key, secret)?;
        }
        let target_id = profile.id.trim().to_owned();
        let profiles = persist_provider_profile(&self.paths, profile)?;
        if let Some(saved) = profiles.iter().find(|item| item.id == target_id) {
            self.sync_provider_into_engine(saved)?;
        }
        Ok(profiles)
    }

    pub fn delete_provider_profile(
        &self,
        provider_id: &str,
    ) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        let target = provider_id.trim();
        let existing = load_provider_profiles(&self.paths)?;
        let old_cred_key = existing
            .iter()
            .find(|item| item.id == target)
            .map(|item| item.credential_key.clone());

        let profiles = remove_provider_profile(&self.paths, target)?;
        if let Some(cred_key) = old_cred_key
            && !profiles.iter().any(|item| item.credential_key == cred_key)
        {
            let _ = delete_provider_secret(&cred_key);
        }
        let _ = self.engine.remove_provider(target);
        if let Some(default_profile) = profiles.iter().find(|item| item.is_default) {
            let _ = self.sync_provider_into_engine(default_profile);
        }
        Ok(profiles)
    }

    pub fn set_default_provider_profile(
        &self,
        provider_id: &str,
    ) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        let target = provider_id.trim();
        let profiles = update_default_provider_profile(&self.paths, target)?;
        if let Some(profile) = profiles.iter().find(|item| item.id == target) {
            self.sync_provider_into_engine(profile)?;
            let _ = self.engine.set_default_provider(&profile.id);
        }
        Ok(profiles)
    }

    pub fn set_default_provider_and_model(
        &self,
        provider_id: &str,
        model: Option<&str>,
    ) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        let target = provider_id.trim();
        let profiles = update_default_provider_profile_and_model(&self.paths, target, model)?;
        if let Some(profile) = profiles.iter().find(|item| item.id == target)
            && self
                .engine
                .set_default_provider_and_model(&profile.id, Some(&profile.model))
                .is_err()
        {
            self.sync_provider_into_engine(profile)?;
            let _ = self.engine.set_default_provider(&profile.id);
        }
        Ok(profiles)
    }

    pub fn detect_env_providers(&self) -> Vec<DetectedEnvProvider> {
        scan_env_providers()
    }

    pub fn import_env_provider(
        &self,
        env_var: &str,
    ) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        let Some((mut profile, secret)) = env_provider_template(env_var) else {
            return Err(HarnessError::Agent(format!(
                "environment variable `{env_var}` is missing or empty"
            )));
        };
        if load_provider_profiles(&self.paths)?.is_empty() {
            profile.is_default = true;
        }
        self.save_provider_profile_with_secret(profile, Some(&secret))
    }

    pub fn test_provider_connection(
        &self,
        profile: &LiliaProviderProfile,
        secret_override: Option<&str>,
    ) -> Result<ProviderConnectionTestResult, HarnessError> {
        probe_provider_connection(profile, secret_override)
    }

    pub fn list_provider_models(
        &self,
        profile: &LiliaProviderProfile,
        secret_override: Option<&str>,
    ) -> Result<Vec<String>, HarnessError> {
        fetch_provider_models(profile, secret_override)
    }

    pub fn list_provider_models_with_metadata(
        &self,
        profile: &LiliaProviderProfile,
        secret_override: Option<&str>,
    ) -> Result<Vec<DiscoveredProviderModel>, HarnessError> {
        fetch_provider_models_with_metadata(profile, secret_override)
    }

    fn sync_provider_into_engine(
        &self,
        profile: &LiliaProviderProfile,
    ) -> Result<(), HarnessError> {
        if let Some(cfg) = profile_to_provider_config(profile)? {
            self.engine.upsert_provider(cfg)?;
            self.engine
                .set_provider_fallback(&profile.id, profile.fallback_provider_id.as_deref());
            if profile.is_default {
                let _ = self.engine.set_default_provider(&profile.id);
            }
        } else {
            let _ = self.engine.remove_provider(&profile.id);
        }
        Ok(())
    }

    pub fn list_provider_profiles(&self) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        load_provider_profiles(&self.paths)
    }

    pub fn builtin_provider_presets(&self) -> Vec<LiliaProviderPreset> {
        catalog_provider_presets()
    }

    pub fn rename_provider_profile(
        &self,
        old_id: &str,
        mut new_profile: LiliaProviderProfile,
        api_key: Option<&str>,
    ) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        let old_trimmed = old_id.trim();
        let trimmed_secret = api_key.map(str::trim).filter(|v| !v.is_empty());
        if let Some(secret) = trimmed_secret {
            new_profile.credential_key = store_provider_secret_with_rotation(
                &new_profile.id,
                &new_profile.credential_key,
                secret,
            )?;
        }
        let target_id = new_profile.id.trim().to_owned();
        let profiles = rename_saved_provider_profile(&self.paths, old_trimmed, new_profile)?;
        if target_id != old_trimmed {
            let _ = self.engine.remove_provider(old_trimmed);
        }
        if let Some(saved) = profiles.iter().find(|item| item.id == target_id) {
            self.sync_provider_into_engine(saved)?;
        }
        Ok(profiles)
    }

    pub fn workspace_git_status(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_status(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_diff(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitDiffResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_diff(&sandbox).map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_diff_staged(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitDiffResult, HarnessError> {
        self.workspace_git_diff_staged_with_limit(workspace, DEFAULT_MAX_DIFF_BYTES)
    }

    pub fn workspace_git_diff_staged_with_limit(
        &self,
        workspace: impl Into<WorkspaceRef>,
        max_bytes: usize,
    ) -> Result<GitDiffResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_diff_staged(&sandbox, max_bytes)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_diff_unstaged(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitDiffResult, HarnessError> {
        self.workspace_git_diff_unstaged_with_limit(workspace, DEFAULT_MAX_DIFF_BYTES)
    }

    pub fn workspace_git_diff_unstaged_with_limit(
        &self,
        workspace: impl Into<WorkspaceRef>,
        max_bytes: usize,
    ) -> Result<GitDiffResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_diff_unstaged(&sandbox, max_bytes)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_show_commit(
        &self,
        workspace: impl Into<WorkspaceRef>,
        rev: &str,
        max_bytes: usize,
    ) -> Result<(String, bool), HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_show_commit(&sandbox, rev, max_bytes)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stage_file(
        &self,
        workspace: impl Into<WorkspaceRef>,
        path: &str,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stage_file(&sandbox, path)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_unstage_file(
        &self,
        workspace: impl Into<WorkspaceRef>,
        path: &str,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_unstage_file(&sandbox, path)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_discard_file(
        &self,
        workspace: impl Into<WorkspaceRef>,
        path: &str,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[path], || {
                lilia_plugin_coding::git_discard_file(&sandbox, path)
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stage_hunk(
        &self,
        workspace: impl Into<WorkspaceRef>,
        path: &str,
        hunk: &lilia_plugin_coding::ShownHunk,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stage_hunk(&sandbox, path, hunk)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_unstage_hunk(
        &self,
        workspace: impl Into<WorkspaceRef>,
        path: &str,
        hunk: &lilia_plugin_coding::ShownHunk,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_unstage_hunk(&sandbox, path, hunk)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_revert_hunk(
        &self,
        workspace: impl Into<WorkspaceRef>,
        path: &str,
        hunk: &lilia_plugin_coding::ShownHunk,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[path], || {
                lilia_plugin_coding::git_revert_hunk(&sandbox, path, hunk)
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_commit(
        &self,
        workspace: impl Into<WorkspaceRef>,
        message: &str,
    ) -> Result<GitCommitResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_commit(&sandbox, message)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stage_all(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stage_all(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_unstage_all(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_unstage_all(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_list_branches(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<Vec<GitBranchInfo>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_list_branches(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_checkout_branch(
        &self,
        workspace: impl Into<WorkspaceRef>,
        branch: &str,
        create: bool,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_checkout_branch(&sandbox, branch, create)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_fetch(
        &self,
        workspace: impl Into<WorkspaceRef>,
        remote: Option<&str>,
        prune: bool,
    ) -> Result<GitTransferResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_fetch(&sandbox, remote, prune)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_pull(
        &self,
        workspace: impl Into<WorkspaceRef>,
        remote: Option<&str>,
        branch: Option<&str>,
        rebase: bool,
    ) -> Result<GitTransferResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_pull(&sandbox, remote, branch, rebase)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_push(
        &self,
        workspace: impl Into<WorkspaceRef>,
        remote: Option<&str>,
        branch: Option<&str>,
        set_upstream: bool,
    ) -> Result<GitTransferResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_push(&sandbox, remote, branch, set_upstream)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stash_push(
        &self,
        workspace: impl Into<WorkspaceRef>,
        message: Option<&str>,
        include_untracked: bool,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stash_push(&sandbox, message, include_untracked)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stash_pop(
        &self,
        workspace: impl Into<WorkspaceRef>,
        index: Option<usize>,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stash_pop(&sandbox, index)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stash_list(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<Vec<GitStashEntry>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stash_list(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_status_detailed(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitDetailedStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_status_detailed(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_resolve_conflict(
        &self,
        workspace: impl Into<WorkspaceRef>,
        path: &str,
        side: GitConflictSide,
    ) -> Result<GitDetailedStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[path], || {
                lilia_plugin_coding::git_resolve_conflict(&sandbox, path, side)
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_merge_abort(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitDetailedStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_merge_abort(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_rebase_continue(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<GitDetailedStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_rebase_continue(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_branch_delete(
        &self,
        workspace: impl Into<WorkspaceRef>,
        branch: &str,
        force: bool,
    ) -> Result<Vec<GitBranchInfo>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_branch_delete(&sandbox, branch, force)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_list_remote_branches(
        &self,
        workspace: impl Into<WorkspaceRef>,
        remote: Option<&str>,
    ) -> Result<Vec<GitRemoteBranchInfo>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_list_remote_branches(&sandbox, remote)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_list_branch_details(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<Vec<GitBranchDetail>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_list_branch_details(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_commit_with_options(
        &self,
        workspace: impl Into<WorkspaceRef>,
        message: &str,
        amend: bool,
    ) -> Result<GitCommitResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_commit_with_options(&sandbox, message, amend)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stash_apply(
        &self,
        workspace: impl Into<WorkspaceRef>,
        index: Option<usize>,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stash_apply(&sandbox, index)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stash_drop(
        &self,
        workspace: impl Into<WorkspaceRef>,
        index: Option<usize>,
    ) -> Result<Vec<GitStashEntry>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stash_drop(&sandbox, index)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_stash_show(
        &self,
        workspace: impl Into<WorkspaceRef>,
        index: Option<usize>,
        max_bytes: usize,
    ) -> Result<GitDiffResult, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_stash_show(&sandbox, index, max_bytes)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_log(
        &self,
        workspace: impl Into<WorkspaceRef>,
        limit: usize,
        branch: Option<&str>,
    ) -> Result<Vec<GitLogEntry>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_log(&sandbox, limit, branch)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_worktree_list(
        &self,
        workspace: impl Into<WorkspaceRef>,
    ) -> Result<Vec<WorktreeInfo>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_worktree_list(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_worktree_add_under(
        &self,
        workspace: impl Into<WorkspaceRef>,
        approved_root: &Path,
        worktree_path: &Path,
        branch_name: Option<&str>,
    ) -> Result<GitWorktreeCreated, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_worktree_add_under(
            &sandbox,
            approved_root,
            worktree_path,
            branch_name,
        )
        .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_worktree_remove_under(
        &self,
        workspace: impl Into<WorkspaceRef>,
        approved_root: &Path,
        worktree_path: &Path,
        force: bool,
    ) -> Result<(), HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        lilia_plugin_coding::git_worktree_remove_under(
            &sandbox,
            approved_root,
            worktree_path,
            force,
        )
        .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_create_dir(
        &self,
        workspace: impl Into<WorkspaceRef>,
        rel_path: &str,
    ) -> Result<PathBuf, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[rel_path], || sandbox.create_dir(rel_path))
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_rename_path(
        &self,
        workspace: impl Into<WorkspaceRef>,
        from_rel: &str,
        to_rel: &str,
    ) -> Result<PathBuf, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[from_rel, to_rel], || {
                sandbox.rename_path(from_rel, to_rel)
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_delete_dir(
        &self,
        workspace: impl Into<WorkspaceRef>,
        rel_path: &str,
        recursive: bool,
    ) -> Result<(), HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[rel_path], || {
                sandbox.delete_dir(rel_path, recursive)
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn list_conversation_checkpoints(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<WorkspaceCheckpointSummary>, HarnessError> {
        self.conversation_bridge()
            .list_conversation_checkpoints(conversation_id)
    }

    pub fn preview_conversation_checkpoint_restore(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<CheckpointRestorePreview, HarnessError> {
        self.conversation_bridge()
            .preview_conversation_checkpoint_restore(conversation_id, turn_id)
    }

    pub fn restore_conversation_checkpoint(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.conversation_bridge()
            .restore_conversation_checkpoint(conversation_id, turn_id)
    }

    pub fn undo_last_conversation_restore(
        &self,
        conversation_id: &ConversationId,
        undo_id: &str,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.conversation_bridge()
            .undo_last_conversation_restore(conversation_id, undo_id)
    }

    pub fn restore_conversation_checkpoint_with_options(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        rewind_conversation: bool,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.conversation_bridge()
            .restore_conversation_checkpoint_with_options(
                conversation_id,
                turn_id,
                rewind_conversation,
            )
    }

    pub fn restore_conversation_checkpoint_anyway(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        choice: &RestoreChoice,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.conversation_bridge()
            .restore_conversation_checkpoint_anyway(conversation_id, turn_id, choice)
    }

    /// Files with edits the user has not saved, by path with links resolved. The agent cannot write
    /// them.
    pub fn set_unsaved_files(&self, files: BTreeSet<PathBuf>) {
        self.engine.set_unsaved_files(files);
    }

    pub fn lsp_manager(&self) -> Arc<LspManager> {
        self.engine.lsp_manager()
    }

    pub fn conversation_id_for_session(&self, session_id: &str) -> Option<ConversationId> {
        self.engine.conversation_id_for_session(session_id)
    }

    pub fn agent_processes(&self) -> &crate::AgentProcessManager {
        self.engine.agent_processes()
    }

    /// What to call the agents that a conversation can send off, by their names in lower case.
    pub fn subagent_labels(&self, conversation: &ConversationId) -> BTreeMap<String, String> {
        let bridge = self.conversation_bridge();
        let Ok(Some(session)) = bridge.bound_session(conversation) else {
            return Default::default();
        };
        let agents = self.engine.discover_custom_agents(&session);
        let named = agents
            .iter()
            .map(|agent| (agent.name.as_str(), agent.display_name.as_deref()));
        let builtin = || lilia_contracts::BUILTIN_AGENTS.iter();
        let mut taken = vec![crate::subagent::DEFAULT_ROLE];
        taken.extend(builtin().flat_map(|agent| [agent.name, agent.display_name]));
        let labels = crate::agent_labels(named, &taken);
        builtin()
            .map(|agent| (agent.name.to_owned(), agent.display_name.to_owned()))
            .chain(
                labels
                    .into_iter()
                    .map(|(name, label)| (name.to_ascii_lowercase(), label)),
            )
            .collect()
    }

    /// The agents that a conversation in `directory` can send off, and those that others of the
    /// same name replace.
    pub fn agent_catalog(&self, directory: Option<&std::path::Path>) -> crate::AgentCatalog {
        self.engine.subagent_manager().agent_catalog(directory)
    }

    /// Of `subagents`, which the conversation shows, by id.
    pub fn subagent_overviews(
        &self,
        conversation_id: &ConversationId,
        subagents: &[SubagentNode],
    ) -> BTreeMap<String, crate::SubagentOverview> {
        self.conversation_bridge()
            .subagent_overviews(conversation_id, subagents)
    }

    pub fn command_isolation(&self) -> crate::CommandIsolationPrefs {
        self.engine.command_isolation()
    }

    pub fn set_command_isolation(
        &self,
        prefs: crate::CommandIsolationPrefs,
    ) -> Result<(), HarnessError> {
        self.engine.set_command_isolation(prefs)
    }

    pub fn terminal_execution_tracker(&self) -> Arc<TerminalExecutionTracker> {
        self.engine.terminal_execution_tracker()
    }

    pub fn subscribe_terminal_stream(&self) -> TerminalStreamSubscription {
        self.engine.subscribe_terminal_stream()
    }

    pub fn subscribe_subagent_live(&self) -> SubagentLiveSubscription {
        self.engine.subscribe_subagent_live()
    }

    pub fn conversation_todos(&self, conversation_id: &ConversationId) -> Vec<crate::TodoItem> {
        self.engine.todos().list(conversation_id)
    }

    pub fn set_subagent_approval_broker(&self, broker: Option<Arc<dyn SubagentApprovalBroker>>) {
        self.engine.set_subagent_approval_broker(broker);
    }

    pub fn pty_sessions(&self) -> Arc<PtySessionManager> {
        self.engine.pty_sessions()
    }

    pub fn terminal_service(&self) -> Arc<LiliaPtyTerminalService> {
        self.engine.terminal_service()
    }

    pub fn has_working_subagent(&self, conversation_id: &ConversationId) -> bool {
        self.engine().subagent_manager().has_active(conversation_id)
    }

    pub fn conversation_subagents(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<SubagentNode>, HarnessError> {
        self.conversation_bridge()
            .conversation_subagents(conversation_id)
    }

    pub fn abort_subagent(
        &self,
        conversation_id: &ConversationId,
        subagent_id: &str,
    ) -> Result<bool, HarnessError> {
        self.conversation_bridge()
            .abort_subagent(conversation_id, subagent_id)
    }

    pub fn spawn_subagent(
        &self,
        conversation_id: &ConversationId,
        request: SubagentSpawnRequest,
    ) -> Result<SubagentExecutionResult, HarnessError> {
        self.conversation_bridge()
            .spawn_subagent(conversation_id, request)
    }

    /// Lets a subagent that did not finish go on in the background. Fails with
    /// [`HarnessError::SubagentStays`] if it cannot.
    pub fn continue_subagent(
        &self,
        conversation_id: &ConversationId,
        subagent_id: &str,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .continue_subagent(conversation_id, subagent_id)
    }

    pub fn inspect_subagent_worktree_diff(
        &self,
        subagent_id: &str,
    ) -> Result<SubagentWorktreeDiff, HarnessError> {
        self.conversation_bridge()
            .inspect_subagent_worktree_diff(subagent_id)
    }

    pub fn merge_subagent_worktree(
        &self,
        subagent_id: &str,
        cleanup_after_merge: bool,
    ) -> Result<SubagentWorktreeMergeResult, HarnessError> {
        self.conversation_bridge()
            .merge_subagent_worktree(subagent_id, cleanup_after_merge)
    }

    pub fn cleanup_subagent_worktree(&self, subagent_id: &str) -> Result<bool, HarnessError> {
        self.conversation_bridge()
            .cleanup_subagent_worktree(subagent_id)
    }

    // --- Memory ---

    pub fn memory_service(&self) -> Arc<MemoryService> {
        Arc::clone(&self.memory_service)
    }

    // --- Automations & Proactive Scheduler ---

    pub fn automation_service(&self) -> Arc<AutomationService> {
        Arc::clone(&self.automation_service)
    }

    pub fn list_automations(&self) -> Result<Vec<AutomationSpec>, HarnessError> {
        self.automation_service.list_automations()
    }

    pub fn get_automation(&self, id: &str) -> Result<Option<AutomationSpec>, HarnessError> {
        self.automation_service.get_automation(id)
    }

    pub fn save_automation(
        &self,
        input: SaveAutomationInput,
    ) -> Result<AutomationSpec, HarnessError> {
        self.automation_service.save_automation(input)
    }

    pub fn toggle_automation(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<AutomationSpec, HarnessError> {
        self.automation_service.toggle_automation(id, enabled)
    }

    pub fn delete_automation(&self, id: &str) -> Result<bool, HarnessError> {
        self.automation_service
            .delete_automation(id, &self.turn_executor())
    }

    pub fn list_automation_runs(
        &self,
        automation_id: Option<&str>,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError> {
        self.automation_service.list_automation_runs(automation_id)
    }

    pub fn run_automation_now(&self, id: &str) -> Result<AutomationRunRecord, HarnessError> {
        self.turn_executor().run_automation_now(id)
    }

    // --- Legacy Import (Explicit Read-Only) ---

    pub fn preview_legacy_import(
        &self,
        source_path: impl AsRef<Path>,
    ) -> Result<LegacyImportPreview, HarnessError> {
        Ok(inspect_legacy_import(source_path)?)
    }

    pub fn execute_legacy_import(
        &self,
        source_path: impl AsRef<Path>,
    ) -> Result<LegacyImportReport, HarnessError> {
        Ok(run_legacy_import(self.product_store.as_ref(), source_path)?)
    }

    pub fn list_migration_runs(&self) -> Result<Vec<MigrationRunRecord>, HarnessError> {
        Ok(query_migration_runs(self.product_store.as_ref())?)
    }

    pub fn domain_summary(&self) -> Result<DomainSummary, HarnessError> {
        read_domain_summary(self.product_store.as_ref())
    }

    pub fn plugins_dir(&self) -> PathBuf {
        self.paths.home().join("plugins")
    }

    pub fn ptc_artifacts_dir(&self) -> PathBuf {
        self.paths.product_artifacts_root().join("ptc")
    }

    pub fn browser_artifacts_dir(&self) -> PathBuf {
        self.paths.product_artifacts_root().join("browser")
    }

    pub fn remote_dir(&self) -> PathBuf {
        self.paths.home().join("remote")
    }

    pub fn browser_sessions(&self) -> Arc<BrowserSessionManager> {
        self.engine.browser_sessions()
    }

    pub fn browser_available(&self) -> bool {
        self.engine.browser_sessions().is_available()
    }

    pub fn browser_backend_name(&self) -> &'static str {
        self.engine.browser_sessions().backend_name()
    }

    pub fn browser_states(&self) -> Vec<BrowserState> {
        self.engine.browser_sessions().list_states()
    }

    pub fn browser_human_takeover(
        &self,
        scope: &BrowserScope,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self.engine.browser_sessions().human_takeover(scope)?)
    }

    pub fn browser_human_resume(&self, scope: &BrowserScope) -> Result<BrowserState, HarnessError> {
        Ok(self.engine.browser_sessions().human_resume_agent(scope)?)
    }

    pub fn browser_close_scope(&self, scope: &BrowserScope) -> Result<(), HarnessError> {
        Ok(self.engine.browser_sessions().close_scope(scope)?)
    }

    pub fn browser_pending_host_requests(&self) -> Vec<BrowserHostRequest> {
        self.engine.browser_sessions().pending_host_requests()
    }

    pub fn browser_decide_host_request(
        &self,
        id: u64,
        decision: BrowserHostDecision,
    ) -> Result<BrowserHostDecisionReceipt, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .decide_host_request(id, decision)?)
    }

    pub fn browser_host_navigate(
        &self,
        scope: &BrowserScope,
        url: &str,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self.engine.browser_sessions().host_navigate(scope, url)?)
    }

    pub fn browser_host_back(&self, scope: &BrowserScope) -> Result<BrowserState, HarnessError> {
        Ok(self.engine.browser_sessions().host_back(scope)?)
    }

    pub fn browser_host_forward(&self, scope: &BrowserScope) -> Result<BrowserState, HarnessError> {
        Ok(self.engine.browser_sessions().host_forward(scope)?)
    }

    pub fn browser_host_reload(&self, scope: &BrowserScope) -> Result<BrowserState, HarnessError> {
        Ok(self.engine.browser_sessions().host_reload(scope)?)
    }

    pub fn browser_host_screenshot(
        &self,
        scope: &BrowserScope,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self.engine.browser_sessions().host_screenshot(scope)?)
    }

    pub fn browser_host_execute(
        &self,
        scope: &BrowserScope,
        operation: crate::BrowserOperation,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_execute(scope, operation)?)
    }

    pub fn browser_host_pointer(
        &self,
        scope: &BrowserScope,
        input: crate::BrowserSurfacePointerInput,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_pointer(scope, input)?)
    }

    pub fn browser_host_wheel(
        &self,
        scope: &BrowserScope,
        input: crate::BrowserSurfaceWheelInput,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_wheel(scope, input)?)
    }

    pub fn browser_host_key(
        &self,
        scope: &BrowserScope,
        input: crate::BrowserSurfaceKeyInput,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_key(scope, input)?)
    }

    pub fn browser_host_text(
        &self,
        scope: &BrowserScope,
        text: &str,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_text(scope, text)?)
    }

    pub fn browser_page_text_excerpt(&self, scope: &BrowserScope) -> Option<String> {
        self.engine.browser_sessions().page_text_excerpt(scope)
    }

    pub fn browser_resolve_screenshot_path(
        &self,
        opaque_ref: &str,
    ) -> Result<PathBuf, HarnessError> {
        self.engine.browser_resolve_screenshot_path(opaque_ref)
    }

    pub fn shutdown_browser(&self) {
        self.engine.shutdown_browser();
    }

    pub fn browser_set_visible_window(&self, visible: bool) -> Result<bool, HarnessError> {
        Ok(self.engine.browser_sessions().set_visible_window(visible)?)
    }

    pub fn browser_is_visible_window(&self) -> bool {
        self.engine.browser_sessions().is_visible_window()
    }

    pub fn browser_set_allow_localhost(&self, allow: bool) -> bool {
        self.engine.browser_sessions().set_allow_localhost(allow)
    }

    pub fn browser_is_allow_localhost(&self) -> bool {
        self.engine.browser_sessions().is_allow_localhost()
    }

    pub fn browser_set_viewport(
        &self,
        width: u32,
        height: u32,
    ) -> Result<(u32, u32), HarnessError> {
        Ok(self.engine.browser_sessions().set_viewport(width, height)?)
    }

    pub fn browser_set_viewport_with_scale(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<(u32, u32), HarnessError> {
        Ok(self.engine.browser_sessions().set_viewport_with_scale(
            width,
            height,
            device_scale_factor,
        )?)
    }

    pub fn browser_start_screencast(&self, scope: &BrowserScope) -> Result<(), HarnessError> {
        Ok(self.engine.browser_sessions().start_screencast(scope)?)
    }

    pub fn browser_stop_screencast(&self, scope: &BrowserScope) -> Result<(), HarnessError> {
        Ok(self.engine.browser_sessions().stop_screencast(scope)?)
    }

    pub fn browser_take_latest_screencast_frame(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<crate::BrowserScreencastFrame>, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .take_latest_screencast_frame(scope)?)
    }

    pub fn browser_evaluate_console(
        &self,
        scope: &BrowserScope,
        expression: &str,
    ) -> Result<BrowserConsoleLogEntry, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .evaluate_console(scope, expression)?)
    }

    pub fn browser_host_composition(
        &self,
        scope: &BrowserScope,
        input: crate::BrowserSurfaceCompositionInput,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_composition(scope, input)?)
    }

    pub fn read_mcp_resource(
        &self,
        conversation_id: &lilia_contracts::ConversationId,
        server_name: &str,
        uri: &str,
    ) -> Result<serde_json::Value, HarnessError> {
        self.engine
            .read_conversation_mcp_resource(conversation_id, server_name, uri)
    }

    pub fn browser_viewport(&self) -> (u32, u32) {
        self.engine.browser_sessions().viewport()
    }

    pub fn browser_capture_viewport_if_dirty(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<BrowserState>, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .capture_viewport_if_dirty(scope)?)
    }

    pub fn browser_console_logs(
        &self,
        scope: &BrowserScope,
        limit: usize,
    ) -> Vec<BrowserConsoleLogEntry> {
        self.engine.browser_sessions().console_logs(scope, limit)
    }

    pub fn browser_network_logs(
        &self,
        scope: &BrowserScope,
        limit: usize,
    ) -> Vec<BrowserNetworkLogEntry> {
        self.engine.browser_sessions().network_logs(scope, limit)
    }

    pub fn browser_clear_logs(&self, scope: &BrowserScope) {
        self.engine.browser_sessions().clear_logs(scope);
    }

    pub fn subagent_transcript(
        &self,
        subagent_id: &str,
    ) -> Result<Vec<crate::SubagentTranscriptEntry>, HarnessError> {
        self.engine.subagent_transcript(subagent_id)
    }

    pub fn remote_manager(&self) -> Arc<RemoteControlManager> {
        Arc::clone(&self.remote_manager)
    }

    pub fn remote_handler(&self) -> Arc<HarnessRemoteCommandHandler> {
        Arc::new(HarnessRemoteCommandHandler::new(
            self.paths.clone(),
            Arc::clone(&self.product_store),
            Arc::clone(&self.engine),
            self.scope_manager.clone(),
            Arc::clone(&self.shared_mode),
        ))
    }

    pub fn remote_status(&self) -> Result<RemoteControlStatus, HarnessError> {
        Ok(self.remote_manager.status()?)
    }

    pub fn remote_set_host_enabled(
        &self,
        enabled: bool,
    ) -> Result<RemoteControlStatus, HarnessError> {
        Ok(self.remote_manager.set_host_enabled(enabled)?)
    }

    pub fn remote_set_pc_name(&self, pc_name: &str) -> Result<RemoteControlStatus, HarnessError> {
        Ok(self.remote_manager.set_pc_name(pc_name)?)
    }

    pub fn remote_set_keep_awake_enabled(
        &self,
        enabled: bool,
    ) -> Result<RemoteControlStatus, HarnessError> {
        Ok(self.remote_manager.set_keep_awake_enabled(enabled)?)
    }

    pub fn remote_configured_port(&self) -> u16 {
        self.remote_manager.configured_port()
    }

    pub fn remote_set_configured_port(
        &self,
        port: u16,
    ) -> Result<RemoteControlStatus, HarnessError> {
        Ok(self.remote_manager.set_configured_port(port)?)
    }

    pub fn remote_require_hmac(&self) -> bool {
        self.remote_manager.require_hmac()
    }

    pub fn remote_set_require_hmac(&self, require: bool) -> Result<(), HarnessError> {
        let _ = self.remote_manager.set_require_hmac(require)?;
        Ok(())
    }

    pub fn remote_start_pairing(
        &self,
        bridge_url: &str,
    ) -> Result<ActivePairingView, HarnessError> {
        Ok(self.remote_manager.start_pairing(bridge_url)?)
    }

    pub fn remote_cancel_pairing(&self) -> Result<RemoteControlStatus, HarnessError> {
        Ok(self.remote_manager.cancel_pairing()?)
    }

    pub fn remote_pair_device(
        &self,
        input: PairDeviceInput,
    ) -> Result<PairedDeviceSummary, HarnessError> {
        Ok(self.remote_manager.pair_device(input)?)
    }

    pub fn remote_revoke_device(
        &self,
        device_id: &str,
    ) -> Result<RemoteControlStatus, HarnessError> {
        Ok(self.remote_manager.revoke_device(device_id)?)
    }

    pub fn remote_dispatch_envelope(
        &self,
        envelope: RemoteDispatchEnvelope,
    ) -> Result<serde_json::Value, HarnessError> {
        let handler = self.remote_handler();
        Ok(self
            .remote_manager
            .dispatch_envelope(envelope, handler.as_ref())?)
    }

    pub fn start_remote_bridge(
        &self,
        addr: SocketAddr,
    ) -> Result<RemoteBridgeServer, HarnessError> {
        let handler: Arc<dyn RemoteCommandHandler> = self.remote_handler();
        RemoteBridgeServer::start(addr, Arc::clone(&self.remote_manager), handler)
    }

    pub fn start_local_remote_bridge(&self) -> Result<RemoteBridgeServer, HarnessError> {
        let handler: Arc<dyn RemoteCommandHandler> = self.remote_handler();
        RemoteBridgeServer::start_loopback(Arc::clone(&self.remote_manager), handler)
    }

    pub fn start_lan_remote_bridge(&self) -> Result<RemoteBridgeServer, HarnessError> {
        let handler: Arc<dyn RemoteCommandHandler> = self.remote_handler();
        RemoteBridgeServer::start_lan(Arc::clone(&self.remote_manager), handler)
    }

    pub async fn start_remote_bridge_async(
        &self,
        addr: SocketAddr,
    ) -> Result<RemoteBridgeHandle, HarnessError> {
        let handler: Arc<dyn RemoteCommandHandler> = self.remote_handler();
        Ok(start_bridge(addr, Arc::clone(&self.remote_manager), handler).await?)
    }

    pub fn inspect_runtime(&self) -> Result<RuntimeIntrospection, HarnessError> {
        Ok(creator_inspect_runtime(&self.creator_config())?)
    }

    pub fn inspect_prompt_assembly(
        &self,
        conversation_id: Option<&ConversationId>,
    ) -> PromptAssemblyInspection {
        let target = self.engine.resolve_prompt_target(
            self.active_profile.profile_id.as_str(),
            conversation_id,
            None,
            None,
        );
        self.engine.inspect_prompt_assembly(
            target.mode,
            &target.profile_id,
            &target.user_custom_instructions,
            &target.model_id,
            &target.protocol_family,
            target.plan_mode,
        )
    }

    pub fn list_user_plugins(&self) -> Result<Vec<UserPluginSummary>, HarnessError> {
        Ok(creator_list_user_plugins(
            &self.plugins_dir(),
            &self.plugin_record,
        )?)
    }

    pub fn validate_user_plugin(
        &self,
        plugin_id: &str,
    ) -> Result<PluginValidationReport, HarnessError> {
        Ok(creator_validate_user_plugin(
            &self.plugins_dir(),
            plugin_id,
        )?)
    }

    pub fn validate_user_plugin_with_options(
        &self,
        plugin_id: &str,
        options: &ValidationOptions,
    ) -> Result<PluginValidationReport, HarnessError> {
        Ok(creator_validate_user_plugin_with_options(
            &self.plugins_dir(),
            plugin_id,
            options,
            &self.plugin_record,
        )?)
    }

    pub fn scaffold_user_plugin(
        &self,
        request: ScaffoldPluginRequest,
    ) -> Result<ScaffoldPluginResult, HarnessError> {
        Ok(create_user_plugin(&self.creator_config(), &request)?)
    }

    /// Starts a plugin, or starts it anew, as the user asks. It does so again with LiliaCode, even if
    /// the user had stopped it.
    pub fn reload_user_plugin_live(
        &self,
        plugin_id: &str,
        options: &ReloadOptions,
    ) -> Result<PluginReloadReceipt, HarnessError> {
        self.change_plugins(|config| enable_user_plugin(config, plugin_id, options))
    }

    /// Starts a plugin that the user allows as `seen`.
    pub fn allow_user_plugin(
        &self,
        seen: &PluginStart,
        options: &ReloadOptions,
    ) -> Result<PluginReloadReceipt, HarnessError> {
        // A plugin that is allowed for the first time did not get what one of its name before it had.
        if self.plugin_record.consent(seen) == PluginConsent::Missing {
            self.engine
                .permission_modes()
                .forget_plugin(&seen.plugin_id)?;
        }
        self.change_plugins(|config| allow_user_plugin(config, seen, options))
    }

    /// Remembers that the user did not want to run these versions of plugins.
    pub fn decline_user_plugins(
        &self,
        starts: &[(PluginStart, String)],
    ) -> Result<(), HarnessError> {
        Ok(self.plugin_record.decline(starts)?)
    }

    /// Homes of versions that ran every plugin keep those running that they have.
    fn take_in_earlier_plugins(&self) -> Result<(), HarnessError> {
        if self.product_store.plugin_consent_is_required()? {
            return Ok(());
        }
        let taken_in = self.list_user_plugins().and_then(|plugins| {
            let starts: Vec<_> = plugins.into_iter().filter_map(|it| it.start).collect();
            Ok(self.plugin_record.take_in_earlier(&starts)?)
        });
        // Only now is there a chance to tell them from later ones.
        self.product_store.require_plugin_consent()?;
        taken_in
    }

    /// Stops a plugin until the user starts it again.
    pub fn unload_user_plugin(&self, plugin_id: &str) -> Result<PluginUnloadReceipt, HarnessError> {
        self.change_plugins(|config| disable_user_plugin(config, plugin_id))
    }

    pub fn delete_user_plugin(&self, plugin_id: &str) -> Result<PluginDeleteReceipt, HarnessError> {
        self.change_plugins(|config| creator_delete_user_plugin(config, plugin_id))
    }

    /// What the user switched on, by plugin.
    pub fn active_plugin_interfaces(&self) -> Vec<ActiveInterface> {
        lilia_plugin_creator::active_interfaces(&self.creator_config())
    }

    /// Switches the interface of a plugin on as the user `seen` it, or off.
    pub fn choose_plugin_interface(
        &self,
        plugin_id: &str,
        seen: Option<&PluginUi>,
    ) -> Result<(), HarnessError> {
        let config = self.creator_config();
        Ok(lilia_plugin_creator::choose_plugin_interface(
            &config, plugin_id, seen,
        )?)
    }

    fn change_plugins<T>(
        &self,
        change: impl FnOnce(&CreatorPluginConfig) -> Result<T, CreatorError>,
    ) -> Result<T, HarnessError> {
        let changed = change(&self.creator_config());
        // Some of a failed change may have happened.
        let synced = self.sync_mcp_tools_into_profiles();
        self.engine.sync_context_tools();
        let changed = changed?;
        synced?;
        Ok(changed)
    }

    fn creator_config(&self) -> CreatorPluginConfig {
        CreatorPluginConfig::new(
            self.plugins_dir(),
            self.active_mode().as_str(),
            self.scope_manager.clone(),
            self.root_scope.clone(),
            self.engine.tool_registry().clone(),
            self.engine.mounted_context_providers(),
            self.plugin_record.clone(),
        )
        .with_runtime(self.engine.creator_plugin_runtime())
    }

    pub fn notify_project_file_saved(
        &self,
        workspace: impl Into<WorkspaceRef>,
        rel_path: &str,
    ) -> Result<(), HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        self.engine
            .lsp_manager()
            .notify_document_saved(&sandbox, rel_path)
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        Ok(())
    }

    pub fn project_lsp_diagnostics(
        &self,
        workspace: impl Into<WorkspaceRef>,
        rel_path: Option<&str>,
    ) -> Result<Vec<LspFileDiagnostics>, HarnessError> {
        let sandbox = self.workspace_sandbox(workspace)?;
        self.engine
            .lsp_manager()
            .diagnostics(&sandbox, rel_path)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn creator_plugin_runtime(&self) -> Arc<CreatorPluginRuntime> {
        self.engine.creator_plugin_runtime()
    }

    pub fn scope_snapshots(&self) -> Vec<ScopeSnapshot> {
        self.scope_manager.snapshots()
    }

    pub fn status(&self) -> Result<LiliaHarnessStatus, HarnessError> {
        let projects = self.product_store.list_projects()?;
        let conversations = self.product_store.list_conversations()?;
        let (active_mode, profile_id) = self
            .shared_mode
            .lock()
            .map(|guard| (guard.active_mode, guard.profile_id.clone()))
            .unwrap_or_else(|_| (self.active_mode, self.active_profile.profile_id.clone()));
        Ok(LiliaHarnessStatus {
            home_dir: self.paths.home().display().to_string(),
            product_db: self.paths.product_db().display().to_string(),
            active_mode,
            profile_id,
            active_scope_count: self.scope_manager.snapshots().len(),
            project_count: projects.len(),
            task_count: conversations.len(),
        })
    }
}

/// Opens the product database of a home with its default project in place.
pub(crate) fn open_product_store(
    writer: &HomeWriter,
    default_workspace_dir: &Path,
) -> Result<SqliteProductStore, HarnessError> {
    let paths = writer.paths();
    ensure_home_schema_supported(writer)?;
    paths.ensure_layout()?;
    std::fs::create_dir_all(default_workspace_dir)?;
    let store = SqliteProductStore::open(writer)?;
    store.ensure_default_workspace_project(Some(&default_workspace_dir.display().to_string()))?;
    Ok(store)
}

/// Fails when any database of the home `writer` owns was written by a newer LiliaCode. At most a
/// transaction cut short by a crash is rolled back, and SQLite may create the `-wal` and `-shm`
/// files of a database it reads.
pub fn ensure_home_schema_supported(writer: &HomeWriter) -> Result<(), HarnessError> {
    ensure_product_schema_supported(writer)?;
    ensure_session_schema_supported(writer)
}

/// Upgrades the data an older LiliaCode left in the home `writer` owns, so that a failure can be
/// reported before any window opens. Opening the runtime does the same.
pub fn upgrade_home(writer: &HomeWriter) -> Result<(), HarnessError> {
    Ok(SqliteProductStore::upgrade_existing(writer)?)
}

/// Cloneable, `Send + Sync` turn executor that background UI worker threads can use
/// to stream and execute turns without holding a borrow on [`LiliaHarnessRuntime`]. When the user
/// stops a conversation, that also ends what this has yet to run there, so make a new one each time
/// the user wants something.
#[derive(Clone)]
pub struct LiliaTurnExecutor {
    pub(crate) product_store: Arc<SqliteProductStore>,
    pub(crate) product_service: Arc<ProductService>,
    pub(crate) engine: Arc<LiliaAgentEngine>,
    shared_mode: Arc<Mutex<SharedHarnessMode>>,
    automation_service: Arc<AutomationService>,
    pub(crate) home: PathBuf,
    since: StopMark,
}

impl LiliaTurnExecutor {
    pub(crate) fn automations(&self) -> &AutomationService {
        &self.automation_service
    }

    /// See [`LiliaHarnessRuntime::prepare_conversation_workspace`]. Sending a message does this as
    /// well; call it first when the directory is needed before that.
    pub fn prepare_conversation_workspace(
        &self,
        conversation: &ConversationId,
        prompt: &str,
    ) -> Result<PreparedWorkspace, HarnessError> {
        prepare_workspace(&self.product_store, &self.home, conversation, prompt)
    }

    pub(crate) fn conversation_bridge(&self) -> LiliaConversationBridge<'_> {
        let (profile_id, permission_mode) = self
            .shared_mode
            .lock()
            .map(|guard| (guard.profile_id.clone(), guard.default_permission_mode))
            .unwrap_or_else(|_| {
                (
                    format!("lilia.profile.{}", LiliaMode::Standard.as_str()),
                    LiliaPermissionMode::from_agent_mode(
                        LiliaMode::Standard.capabilities().default_permission_mode,
                    ),
                )
            });
        LiliaConversationBridge::new(
            self.product_store.as_ref(),
            self.engine.as_ref(),
            profile_id,
            permission_mode,
        )
        .since(self.since)
    }

    pub fn global_lilia_permission_mode(&self) -> LiliaPermissionMode {
        let (profile_id, fallback) = self
            .shared_mode
            .lock()
            .map(|guard| (guard.profile_id.clone(), guard.default_permission_mode))
            .unwrap_or_else(|_| {
                (
                    format!("lilia.profile.{}", LiliaMode::Standard.as_str()),
                    LiliaPermissionMode::from_agent_mode(
                        LiliaMode::Standard.capabilities().default_permission_mode,
                    ),
                )
            });
        self.engine
            .effective_lilia_permission_mode(None, Some(&profile_id), fallback)
    }

    pub fn set_global_lilia_permission_mode(
        &self,
        mode: LiliaPermissionMode,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_global_lilia_permission_mode(mode)
    }

    pub fn ensure_conversation_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<AgentSession, HarnessError> {
        self.conversation_bridge()
            .ensure_conversation_session(conversation_id)
    }

    pub fn conversation_access_state(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ConversationAccessState, HarnessError> {
        self.conversation_bridge()
            .conversation_access_state(conversation_id)
    }

    pub fn subscribe_session_stream(
        &self,
        session_id: &str,
    ) -> Result<SessionStreamHandle, HarnessError> {
        self.engine.subscribe_session_stream(session_id)
    }

    pub fn subscribe_conversation_stream(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ConversationStreamHandle, HarnessError> {
        self.conversation_bridge()
            .subscribe_conversation_stream(conversation_id)
    }

    pub fn summarize_messages_with_model_override(
        &self,
        profile_id: &str,
        prompt: &str,
        model_override: Option<&str>,
    ) -> Result<String, HarnessError> {
        self.engine
            .summarize_messages_with_model_override(profile_id, prompt, model_override)
    }

    pub fn run_conversation_prompt(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        self.prepare_conversation_workspace(conversation_id, prompt)?;
        self.conversation_bridge()
            .run_conversation_prompt(conversation_id, prompt)
    }

    pub fn run_conversation_prompt_with_parts(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.prepare_conversation_workspace(conversation_id, prompt)?;
        self.conversation_bridge()
            .run_conversation_prompt_with_parts(conversation_id, prompt, parts)
    }

    /// Like [`Self::run_conversation_prompt_with_parts`], and tells the agent what the user has open
    /// in the editor. `turn_id` names the message, see [`crate::new_turn_id`].
    pub fn run_conversation_prompt_with_editor(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        turn_id: String,
    ) -> Result<AgentRunResult, HarnessError> {
        self.prepare_conversation_workspace(conversation_id, prompt)?;
        self.conversation_bridge()
            .run_conversation_prompt_with_editor(conversation_id, prompt, parts, editor, turn_id)
    }

    /// Leaves a message in the conversation that was stopped before it got there, as if it had
    /// not been answered.
    pub fn record_stopped_prompt(
        &self,
        conversation_id: &ConversationId,
        prompt: &str,
        parts: Vec<AgentContentPart>,
        editor: Option<EditorContext>,
        turn_id: String,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge().record_stopped_prompt(
            conversation_id,
            prompt,
            parts,
            editor,
            turn_id,
        )
    }

    pub fn run_prepared_turn(
        &self,
        prepared: PreparedConversationTurn,
    ) -> Result<AgentRunResult, HarnessError> {
        self.prepare_conversation_workspace(&prepared.conversation_id, &prepared.prompt)?;
        self.conversation_bridge().run_prepared_turn(prepared)
    }

    pub fn submit_conversation_approval(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .submit_conversation_approval(conversation_id, turn_id, decisions)
    }

    pub fn submit_conversation_approval_with_reasons(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
        rejection_reasons: HashMap<String, String>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .submit_conversation_approval_with_reasons(
                conversation_id,
                turn_id,
                decisions,
                rejection_reasons,
            )
    }

    pub fn answer_conversation_approvals(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        answers: Vec<ApprovalAnswer>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .answer_conversation_approvals(conversation_id, turn_id, answers)
    }

    pub fn conversation_pending_interactions(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<InteractionRequest>, HarnessError> {
        self.conversation_bridge()
            .conversation_pending_interactions(conversation_id)
    }

    pub fn submit_conversation_interaction(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        resolutions: Vec<InteractionResolution>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge().submit_conversation_interaction(
            conversation_id,
            turn_id,
            resolutions,
        )
    }

    pub fn is_conversation_plan_mode(&self, conversation_id: &ConversationId) -> bool {
        self.conversation_bridge()
            .is_conversation_plan_mode(conversation_id)
    }

    pub fn set_conversation_plan_mode(
        &self,
        conversation_id: &ConversationId,
        enabled: bool,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_plan_mode(conversation_id, enabled)
    }

    pub fn conversation_permission_mode(
        &self,
        conversation_id: &ConversationId,
    ) -> AgentPermissionMode {
        self.conversation_bridge()
            .conversation_permission_mode(conversation_id)
    }

    pub fn set_conversation_permission_mode(
        &self,
        conversation_id: &ConversationId,
        mode: AgentPermissionMode,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_permission_mode(conversation_id, mode)
    }

    pub fn conversation_lilia_permission_mode(
        &self,
        conversation_id: &ConversationId,
    ) -> LiliaPermissionMode {
        self.conversation_bridge()
            .conversation_lilia_permission_mode(conversation_id)
    }

    pub fn set_conversation_lilia_permission_mode(
        &self,
        conversation_id: &ConversationId,
        mode: LiliaPermissionMode,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_lilia_permission_mode(conversation_id, mode)
    }

    pub fn list_permission_rules(&self) -> Vec<PermissionRule> {
        self.engine.permission_modes().list_rules()
    }

    pub fn upsert_permission_rule(&self, rule: PermissionRule) -> Result<(), HarnessError> {
        self.engine.permission_modes().upsert_rule(rule)
    }

    pub fn remove_permission_rule(&self, rule_id: &str) -> Result<bool, HarnessError> {
        self.engine.permission_modes().remove_rule(rule_id)
    }

    pub fn conversation_provider_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<String> {
        self.conversation_bridge()
            .conversation_provider_override(conversation_id)
    }

    pub fn set_conversation_provider_override(
        &self,
        conversation_id: &ConversationId,
        provider_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_provider_override(conversation_id, provider_id)
    }

    pub fn conversation_model_override(&self, conversation_id: &ConversationId) -> Option<String> {
        self.conversation_bridge()
            .conversation_model_override(conversation_id)
    }

    pub fn set_conversation_model_override(
        &self,
        conversation_id: &ConversationId,
        model: Option<&str>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_model_override(conversation_id, model)
    }

    pub fn conversation_mode_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<LiliaMode> {
        self.conversation_bridge()
            .conversation_mode_override(conversation_id)
    }

    pub fn set_conversation_mode_override(
        &self,
        conversation_id: &ConversationId,
        mode: Option<LiliaMode>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_mode_override(conversation_id, mode)
    }

    pub fn conversation_cost_limit_usd(&self, conversation_id: &ConversationId) -> Option<f64> {
        self.conversation_bridge()
            .conversation_cost_limit_usd(conversation_id)
    }

    pub fn set_conversation_cost_limit_usd(
        &self,
        conversation_id: &ConversationId,
        limit: Option<f64>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_cost_limit_usd(conversation_id, limit)
    }

    pub fn conversation_reasoning_effort(
        &self,
        conversation_id: &ConversationId,
    ) -> ReasoningEffort {
        self.conversation_bridge()
            .conversation_reasoning_effort(conversation_id)
    }

    pub fn set_conversation_reasoning_effort(
        &self,
        conversation_id: &ConversationId,
        effort: ReasoningEffort,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_reasoning_effort(conversation_id, effort)
    }

    pub fn conversation_temperature_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<f32> {
        self.conversation_bridge()
            .conversation_temperature_override(conversation_id)
    }

    pub fn set_conversation_temperature_override(
        &self,
        conversation_id: &ConversationId,
        temperature: Option<f32>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_temperature_override(conversation_id, temperature)
    }

    pub fn conversation_max_output_tokens_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<u32> {
        self.conversation_bridge()
            .conversation_max_output_tokens_override(conversation_id)
    }

    pub fn set_conversation_max_output_tokens_override(
        &self,
        conversation_id: &ConversationId,
        max_tokens: Option<u32>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_max_output_tokens_override(conversation_id, max_tokens)
    }

    pub fn conversation_thinking_budget_override(
        &self,
        conversation_id: &ConversationId,
    ) -> Option<u64> {
        self.conversation_bridge()
            .conversation_thinking_budget_override(conversation_id)
    }

    pub fn set_conversation_thinking_budget_override(
        &self,
        conversation_id: &ConversationId,
        budget: Option<u64>,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .set_conversation_thinking_budget_override(conversation_id, budget)
    }

    pub fn allow_tool_for_session(
        &self,
        conversation_id: &ConversationId,
        tool_name: &str,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .allow_tool_for_session(conversation_id, tool_name)
    }

    pub fn session_allowed_tools(&self, conversation_id: &ConversationId) -> Vec<String> {
        self.conversation_bridge()
            .session_allowed_tools(conversation_id)
    }

    pub fn clear_session_allowed_tools(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .clear_session_allowed_tools(conversation_id)
    }

    pub fn list_provider_models(
        &self,
        profile: &LiliaProviderProfile,
        secret_override: Option<&str>,
    ) -> Result<Vec<String>, HarnessError> {
        fetch_provider_models(profile, secret_override)
    }

    pub fn list_provider_models_with_metadata(
        &self,
        profile: &LiliaProviderProfile,
        secret_override: Option<&str>,
    ) -> Result<Vec<DiscoveredProviderModel>, HarnessError> {
        fetch_provider_models_with_metadata(profile, secret_override)
    }

    pub fn interrupt_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<bool, HarnessError> {
        self.conversation_bridge()
            .interrupt_conversation(conversation_id)
    }

    /// The answers that replacing the message `user_turn_index` drops, that is every turn from there
    /// on, and what is left of their work.
    pub fn dropped_answers(
        &self,
        conversation: &ConversationId,
        user_turn_index: usize,
    ) -> Result<DroppedAnswers, HarnessError> {
        dropped_answers::find(
            &self.conversation_bridge(),
            self.product_store.as_ref(),
            &self.engine,
            conversation,
            user_turn_index,
        )
    }

    /// Fails when the conversation changed since `dropped` was read.
    fn check_dropped_answers(
        &self,
        conversation: &ConversationId,
        dropped: &DroppedAnswers,
    ) -> Result<(), HarnessError> {
        dropped_answers::check(
            self.product_store.as_ref(),
            &self.engine,
            conversation,
            dropped,
        )
    }

    /// Puts the files back to what they were before the answers in `dropped`.
    pub fn restore_dropped_answers(
        &self,
        conversation: &ConversationId,
        dropped: &DroppedAnswers,
    ) -> Result<DroppedFilesRestore, HarnessError> {
        self.check_dropped_answers(conversation, dropped)?;
        let bridge = self.conversation_bridge();
        Ok(dropped_answers::restore(&bridge, conversation, dropped))
    }

    /// Like [`Self::prepare_regenerate_session`], but only while nothing else than `dropped` is lost.
    pub fn prepare_regenerate_dropping(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        dropped: &DroppedAnswers,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        let bridge = self.conversation_bridge();
        bridge.prepare_regenerate_if(conversation_id, Some(user_turn_index), || {
            self.check_dropped_answers(conversation_id, dropped)
        })
    }

    /// Like [`Self::prepare_edit_session_with_parts`], but only while nothing else than `dropped` is
    /// lost.
    pub fn prepare_edit_dropping(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
        dropped: &DroppedAnswers,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        let bridge = self.conversation_bridge();
        bridge.prepare_edit_if(conversation_id, user_turn_index, new_prompt, parts, || {
            self.check_dropped_answers(conversation_id, dropped)
        })
    }

    pub fn prepare_regenerate_session(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: Option<usize>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.conversation_bridge()
            .prepare_regenerate_session(conversation_id, user_turn_index)
    }

    pub fn prepare_edit_session(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.conversation_bridge().prepare_edit_session(
            conversation_id,
            user_turn_index,
            new_prompt,
        )
    }

    pub fn prepare_edit_session_with_parts(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<PreparedConversationTurn, HarnessError> {
        self.conversation_bridge().prepare_edit_session_with_parts(
            conversation_id,
            user_turn_index,
            new_prompt,
            parts,
        )
    }

    pub fn regenerate_last_reply(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .regenerate_last_reply(conversation_id)
    }

    pub fn regenerate_from_user_turn(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .regenerate_from_user_turn(conversation_id, user_turn_index)
    }

    pub fn edit_and_resend_user_message(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge().edit_and_resend_user_message(
            conversation_id,
            user_turn_index,
            new_prompt,
        )
    }

    pub fn edit_and_resend_user_message_with_parts(
        &self,
        conversation_id: &ConversationId,
        user_turn_index: usize,
        new_prompt: &str,
        parts: Vec<AgentContentPart>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.conversation_bridge()
            .edit_and_resend_user_message_with_parts(
                conversation_id,
                user_turn_index,
                new_prompt,
                parts,
            )
    }

    pub fn fork_conversation(
        &self,
        conversation_id: &ConversationId,
        at_user_turn_index: Option<usize>,
    ) -> Result<ProductConversation, HarnessError> {
        self.conversation_bridge()
            .fork_conversation(conversation_id, at_user_turn_index)
    }

    pub fn compact_conversation_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<ContextCompactionReport, HarnessError> {
        self.conversation_bridge()
            .compact_conversation_session(conversation_id)
    }

    pub fn compact_conversation_session_with_options(
        &self,
        conversation_id: &ConversationId,
        options: ContextCompactionOptions,
    ) -> Result<ContextCompactionReport, HarnessError> {
        self.conversation_bridge()
            .compact_conversation_session_with_options(conversation_id, options)
    }

    pub fn terminal_execution_tracker(&self) -> Arc<TerminalExecutionTracker> {
        self.engine.terminal_execution_tracker()
    }

    pub fn subscribe_terminal_stream(&self) -> TerminalStreamSubscription {
        self.engine.subscribe_terminal_stream()
    }

    pub fn subscribe_subagent_live(&self) -> SubagentLiveSubscription {
        self.engine.subscribe_subagent_live()
    }

    pub fn conversation_todos(&self, conversation_id: &ConversationId) -> Vec<crate::TodoItem> {
        self.engine.todos().list(conversation_id)
    }

    pub fn set_subagent_approval_broker(&self, broker: Option<Arc<dyn SubagentApprovalBroker>>) {
        self.engine.set_subagent_approval_broker(broker);
    }

    pub fn pty_sessions(&self) -> Arc<PtySessionManager> {
        self.engine.pty_sessions()
    }

    pub fn terminal_service(&self) -> Arc<LiliaPtyTerminalService> {
        self.engine.terminal_service()
    }

    pub fn conversation_subagents(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<SubagentNode>, HarnessError> {
        self.conversation_bridge()
            .conversation_subagents(conversation_id)
    }

    pub fn abort_subagent(
        &self,
        conversation_id: &ConversationId,
        subagent_id: &str,
    ) -> Result<bool, HarnessError> {
        self.conversation_bridge()
            .abort_subagent(conversation_id, subagent_id)
    }

    pub fn spawn_subagent(
        &self,
        conversation_id: &ConversationId,
        request: SubagentSpawnRequest,
    ) -> Result<SubagentExecutionResult, HarnessError> {
        self.conversation_bridge()
            .spawn_subagent(conversation_id, request)
    }

    /// Lets a subagent that did not finish go on in the background. Fails with
    /// [`HarnessError::SubagentStays`] if it cannot.
    pub fn continue_subagent(
        &self,
        conversation_id: &ConversationId,
        subagent_id: &str,
    ) -> Result<(), HarnessError> {
        self.conversation_bridge()
            .continue_subagent(conversation_id, subagent_id)
    }

    pub fn inspect_subagent_worktree_diff(
        &self,
        subagent_id: &str,
    ) -> Result<SubagentWorktreeDiff, HarnessError> {
        self.conversation_bridge()
            .inspect_subagent_worktree_diff(subagent_id)
    }

    pub fn merge_subagent_worktree(
        &self,
        subagent_id: &str,
        cleanup_after_merge: bool,
    ) -> Result<SubagentWorktreeMergeResult, HarnessError> {
        self.conversation_bridge()
            .merge_subagent_worktree(subagent_id, cleanup_after_merge)
    }

    pub fn cleanup_subagent_worktree(&self, subagent_id: &str) -> Result<bool, HarnessError> {
        self.conversation_bridge()
            .cleanup_subagent_worktree(subagent_id)
    }

    pub fn run_automation_now(&self, id: &str) -> Result<AutomationRunRecord, HarnessError> {
        self.automation_service
            .run_automation_now(id, automation_now_unix_ms(), self)
    }

    /// See [`AutomationService::start_due_automations`].
    pub fn start_due_automations(
        &self,
        report: impl Fn(Result<Option<AutomationRunRecord>, HarnessError>) + Clone + Send + 'static,
    ) {
        self.automation_service
            .start_due_automations(automation_now_unix_ms(), self, report);
    }

    /// See [`AutomationService::close_and_interrupt`].
    pub fn close_automations(&self, patience: Duration) {
        self.automation_service.close_and_interrupt(patience, self);
    }

    pub fn list_automation_runs(
        &self,
        automation_id: Option<&str>,
    ) -> Result<Vec<AutomationRunRecord>, HarnessError> {
        self.automation_service.list_automation_runs(automation_id)
    }

    pub fn list_conversation_checkpoints(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<WorkspaceCheckpointSummary>, HarnessError> {
        self.conversation_bridge()
            .list_conversation_checkpoints(conversation_id)
    }

    pub fn preview_conversation_checkpoint_restore(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<CheckpointRestorePreview, HarnessError> {
        self.conversation_bridge()
            .preview_conversation_checkpoint_restore(conversation_id, turn_id)
    }

    pub fn restore_conversation_checkpoint(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.conversation_bridge()
            .restore_conversation_checkpoint(conversation_id, turn_id)
    }

    pub fn undo_last_conversation_restore(
        &self,
        conversation_id: &ConversationId,
        undo_id: &str,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.conversation_bridge()
            .undo_last_conversation_restore(conversation_id, undo_id)
    }

    pub fn restore_conversation_checkpoint_with_options(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        rewind_conversation: bool,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.conversation_bridge()
            .restore_conversation_checkpoint_with_options(
                conversation_id,
                turn_id,
                rewind_conversation,
            )
    }

    pub fn restore_conversation_checkpoint_anyway(
        &self,
        conversation_id: &ConversationId,
        turn_id: &str,
        choice: &RestoreChoice,
    ) -> Result<CheckpointRestoreResult, HarnessError> {
        self.conversation_bridge()
            .restore_conversation_checkpoint_anyway(conversation_id, turn_id, choice)
    }

    pub fn workspace_create_dir(
        &self,
        project_id: &ProjectId,
        rel_path: &str,
    ) -> Result<PathBuf, HarnessError> {
        let sandbox = project_workspace_sandbox_for_store(self.product_store.as_ref(), project_id)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[rel_path], || sandbox.create_dir(rel_path))
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_rename_path(
        &self,
        project_id: &ProjectId,
        from_rel: &str,
        to_rel: &str,
    ) -> Result<PathBuf, HarnessError> {
        let sandbox = project_workspace_sandbox_for_store(self.product_store.as_ref(), project_id)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[from_rel, to_rel], || {
                sandbox.rename_path(from_rel, to_rel)
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_delete_dir(
        &self,
        project_id: &ProjectId,
        rel_path: &str,
        recursive: bool,
    ) -> Result<(), HarnessError> {
        let sandbox = project_workspace_sandbox_for_store(self.product_store.as_ref(), project_id)?;
        self.engine
            .checkpoint_store()
            .watch_user(&sandbox, &[rel_path], || {
                sandbox.delete_dir(rel_path, recursive)
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn browser_set_visible_window(&self, visible: bool) -> Result<bool, HarnessError> {
        Ok(self.engine.browser_sessions().set_visible_window(visible)?)
    }

    pub fn browser_is_visible_window(&self) -> bool {
        self.engine.browser_sessions().is_visible_window()
    }

    pub fn browser_set_allow_localhost(&self, allow: bool) -> bool {
        self.engine.browser_sessions().set_allow_localhost(allow)
    }

    pub fn browser_is_allow_localhost(&self) -> bool {
        self.engine.browser_sessions().is_allow_localhost()
    }

    pub fn browser_set_viewport(
        &self,
        width: u32,
        height: u32,
    ) -> Result<(u32, u32), HarnessError> {
        Ok(self.engine.browser_sessions().set_viewport(width, height)?)
    }

    pub fn browser_set_viewport_with_scale(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<(u32, u32), HarnessError> {
        Ok(self.engine.browser_sessions().set_viewport_with_scale(
            width,
            height,
            device_scale_factor,
        )?)
    }

    pub fn browser_start_screencast(&self, scope: &BrowserScope) -> Result<(), HarnessError> {
        Ok(self.engine.browser_sessions().start_screencast(scope)?)
    }

    pub fn browser_stop_screencast(&self, scope: &BrowserScope) -> Result<(), HarnessError> {
        Ok(self.engine.browser_sessions().stop_screencast(scope)?)
    }

    pub fn browser_take_latest_screencast_frame(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<crate::BrowserScreencastFrame>, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .take_latest_screencast_frame(scope)?)
    }

    pub fn browser_evaluate_console(
        &self,
        scope: &BrowserScope,
        expression: &str,
    ) -> Result<BrowserConsoleLogEntry, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .evaluate_console(scope, expression)?)
    }

    pub fn browser_host_composition(
        &self,
        scope: &BrowserScope,
        input: crate::BrowserSurfaceCompositionInput,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_composition(scope, input)?)
    }

    pub fn read_mcp_resource(
        &self,
        conversation_id: &lilia_contracts::ConversationId,
        server_name: &str,
        uri: &str,
    ) -> Result<serde_json::Value, HarnessError> {
        self.engine
            .read_conversation_mcp_resource(conversation_id, server_name, uri)
    }

    pub fn browser_viewport(&self) -> (u32, u32) {
        self.engine.browser_sessions().viewport()
    }

    pub fn browser_capture_viewport_if_dirty(
        &self,
        scope: &BrowserScope,
    ) -> Result<Option<BrowserState>, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .capture_viewport_if_dirty(scope)?)
    }

    pub fn browser_console_logs(
        &self,
        scope: &BrowserScope,
        limit: usize,
    ) -> Vec<BrowserConsoleLogEntry> {
        self.engine.browser_sessions().console_logs(scope, limit)
    }

    pub fn browser_network_logs(
        &self,
        scope: &BrowserScope,
        limit: usize,
    ) -> Vec<BrowserNetworkLogEntry> {
        self.engine.browser_sessions().network_logs(scope, limit)
    }

    pub fn browser_clear_logs(&self, scope: &BrowserScope) {
        self.engine.browser_sessions().clear_logs(scope);
    }

    pub fn browser_host_pointer(
        &self,
        scope: &BrowserScope,
        input: crate::BrowserSurfacePointerInput,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_pointer(scope, input)?)
    }

    pub fn browser_host_wheel(
        &self,
        scope: &BrowserScope,
        input: crate::BrowserSurfaceWheelInput,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_wheel(scope, input)?)
    }

    pub fn browser_host_key(
        &self,
        scope: &BrowserScope,
        input: crate::BrowserSurfaceKeyInput,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_key(scope, input)?)
    }

    pub fn browser_host_text(
        &self,
        scope: &BrowserScope,
        text: &str,
    ) -> Result<BrowserState, HarnessError> {
        Ok(self
            .engine
            .browser_sessions()
            .host_surface_text(scope, text)?)
    }
}

fn project_directory(project: &Project) -> Option<&str> {
    let git = project.git_workspace.as_ref();
    [
        project.workspace_path.as_deref(),
        git.and_then(|git| git.worktree_path.as_deref()),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|path| !path.is_empty())
}

pub(crate) fn project_workspace_sandbox_for_store(
    product_store: &SqliteProductStore,
    project_id: &ProjectId,
) -> Result<WorkspaceSandbox, HarnessError> {
    let project = product_store.get_project(project_id)?;
    let workspace_path = project_directory(&project).ok_or_else(|| {
        HarnessError::Agent(format!(
            "project `{}` does not define a workspace_path",
            project.id.as_str()
        ))
    })?;
    WorkspaceSandbox::new(workspace_path).map_err(|err| HarnessError::Agent(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_workspace_resolver_honors_and_clears_session_overrides() {
        let home = tempfile::tempdir().expect("temp home");
        let main_ws = tempfile::tempdir().expect("main ws");
        let worktree_ws = tempfile::tempdir().expect("worktree ws");
        let paths = LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Command).expect("writer");
        let store = Arc::new(SqliteProductStore::open(&writer).expect("open db"));

        let resolver = ConversationWorkspaceResolver {
            product_store: store,
            active_workspace_fallback: Arc::new(Mutex::new(Some(main_ws.path().to_path_buf()))),
            subagent_parent_sessions: Arc::new(RwLock::new(HashMap::new())),
            session_workspace_overrides: SessionWorkspaceOverrides::new(),
            static_fallback: None,
            max_read_bytes: DEFAULT_MAX_WORKSPACE_READ_BYTES,
        };

        let resolved_before = resolver
            .resolve_workspace(Some("sess-subagent-1"))
            .expect("resolve main");
        assert_eq!(
            resolved_before.root(),
            std::fs::canonicalize(main_ws.path()).expect("canon main")
        );

        resolver.register_session_workspace_override(
            "sess-subagent-1",
            worktree_ws.path().to_path_buf(),
        );
        let resolved_override = resolver
            .resolve_workspace(Some("sess-subagent-1"))
            .expect("resolve override");
        assert_eq!(
            resolved_override.root(),
            std::fs::canonicalize(worktree_ws.path()).expect("canon worktree")
        );

        resolver.unregister_session_workspace_override("sess-subagent-1");
        let resolved_after = resolver
            .resolve_workspace(Some("sess-subagent-1"))
            .expect("resolve restored");
        assert_eq!(
            resolved_after.root(),
            std::fs::canonicalize(main_ws.path()).expect("canon main")
        );
    }

    #[test]
    fn conversation_stream_handle_follows_session_rebind_and_interrupted_turn_preserves_call_id() {
        let temp = tempfile::tempdir().expect("temp home");
        let ws = temp.path().join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        let runtime = LiliaHarnessRuntime::open_in_dir(temp.path(), LiliaMode::Standard)
            .expect("open runtime");
        let project = runtime
            .create_project("proj", Some(ws.to_string_lossy().as_ref()))
            .expect("proj");
        let conversation = runtime
            .create_conversation(Some(&project.id), "stream test")
            .expect("task");

        // Ensure initial bound session & subscribe via ConversationStreamHandle.
        let s1 = runtime
            .ensure_conversation_session(&conversation.id)
            .expect("s1");
        let mut stream = runtime
            .subscribe_conversation_stream(&conversation.id)
            .expect("subscribe task stream");
        assert_eq!(stream.tracker.current_session_id(), s1.session_id);
        assert!(stream.tracker.matches_session(Some(&s1.session_id)));

        // Rebind conversation onto a compacted/new session mid-turn and append an event there.
        let s2 = runtime
            .engine()
            .create_session("lilia.profile.standard", Some("stream test".into()))
            .expect("s2");
        runtime
            .engine()
            .record_conversation_session_binding(&conversation.id, &s2.session_id, 0);
        assert!(stream.tracker.matches_session(Some(&s2.session_id)));
        runtime
            .engine()
            .append_session_history(
                &s2.session_id,
                Vec::new(),
                vec![mutsuki_agent_contracts::AgentEventEnvelope {
                    session_id: s2.session_id.clone(),
                    sequence: 1,
                    meta: mutsuki_agent_contracts::AgentEventMeta::new("ev-1", "test")
                        .with_turn("turn-rebind"),
                    event: mutsuki_agent_contracts::AgentEvent::FinalResponse {
                        turn_id: "turn-rebind".into(),
                        summary: "rebound ok".into(),
                        result: None,
                    },
                }],
                false,
            )
            .expect("append event on s2");

        let received = stream
            .durable
            .next_timeout(Duration::from_millis(500))
            .expect("next_timeout")
            .expect("expected rebound event");
        assert!(received.iter().any(|env| matches!(
            &env.event,
            mutsuki_agent_contracts::AgentEvent::FinalResponse { summary, .. } if summary == "rebound ok"
        )));
    }
}
