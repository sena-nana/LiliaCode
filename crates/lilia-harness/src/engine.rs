use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lilia_plugin_browser::{
    BrowserBackend, BrowserSessionManager, CONTEXT_PROVIDER_ID as BROWSER_CONTEXT_PROVIDER_ID,
};
use lilia_plugin_coding::{CONTEXT_PROVIDER_ID as CODING_CONTEXT_PROVIDER_ID, CodingPluginConfig};
use lilia_plugin_creator::{
    CONTEXT_PROVIDER_ID as CREATOR_CONTEXT_PROVIDER_ID, CreatorPluginConfig,
};
use lilia_plugin_ptc::PtcPluginConfig;
use lilia_plugin_terminal::TerminalPluginConfig;
use lilia_plugin_workspace::{CONTEXT_PROVIDER_ID, WorkspacePluginConfig, WorkspaceResolver};
use mutsuki_agent_adapter_anthropic::AnthropicMessagesAdapter;
use mutsuki_agent_adapter_api::{CredentialBroker, ModelProtocolAdapter};
use mutsuki_agent_adapter_openai::OpenAiCompatibleAdapter;
use mutsuki_agent_bundle::{
    AdapterBackedModelProvider, AgentLoop, AgentPluginBundle, AgentRuntimeRunner, ModelGateway,
    ModelStreamSubscription, SessionEventSubscription, SessionStore, ToolRegistry,
};
use mutsuki_agent_contracts::{
    AGENT_CONTEXT_PROVIDER_COLLECT_PROTOCOL, AGENT_RUN_PROTOCOL, AgentEvent, AgentMessage,
    AgentRole, AgentRunRequest, AgentRunResult, AgentRuntimeProfile, AgentSession,
    AgentSessionAppendRequest, AgentSessionCreateRequest, AgentSessionForkRequest,
    AgentSessionGetRequest, AgentToolListRequest, CredentialRef, InteractionResolution,
    ModelCapability, PermissionDecision, PermissionRequest, ProviderInstanceDescriptor,
};
use mutsuki_agent_ext_api::UNINJECTED_CONTEXT_COLLECT_PLUGIN_ID;
use mutsuki_runtime_contracts::{
    PluginDeploymentKind, RuntimeProfile, RuntimeProfileMode, Task, TaskHandle, TaskOutcome,
};
use mutsuki_runtime_host::{
    DeferredHostClient, HostRuntime, HostRuntimeConfig, PluginLifetime, PluginScopeManager,
    RuntimeBootstrapper, ScopeId, TokioAsyncExecutor,
};
use mutsuki_runtime_sdk::{HostControl as _, RuntimeClientRef};
use serde_json::json;

use crate::HarnessError;
use crate::mode::{LiliaMode, LiliaProfileSpec};
use crate::session_store::SqliteSessionPersistence;
use crate::subagent::{SubagentNode, project_subagent_tree};
use crate::trajectory::{LiliaTrajectoryView, pending_approvals_from_events};

pub const DEFAULT_MAX_WORKSPACE_READ_BYTES: usize = 512 * 1024;
const DEFAULT_TURN_TIMEOUT_SECS: u64 = 120;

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
    Anthropic {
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
}

#[derive(Clone)]
pub struct LiliaAgentEngineConfig {
    pub sessions_db_path: PathBuf,
    pub workspace_root: Option<PathBuf>,
    pub workspace_resolver: Option<Arc<dyn WorkspaceResolver>>,
    pub plugins_root: Option<PathBuf>,
    pub ptc_artifacts_dir: Option<PathBuf>,
    pub browser_artifacts_dir: Option<PathBuf>,
    pub browser_backend: Option<Arc<dyn BrowserBackend>>,
    pub active_mode: LiliaMode,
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
    pub fn new(sessions_db_path: impl Into<PathBuf>) -> Self {
        Self {
            sessions_db_path: sessions_db_path.into(),
            workspace_root: None,
            workspace_resolver: None,
            plugins_root: None,
            ptc_artifacts_dir: None,
            browser_artifacts_dir: None,
            browser_backend: None,
            active_mode: LiliaMode::Standard,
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

/// In-process Mutsuki AgentKit engine backed by [`HostRuntime`] + [`AgentPluginBundle`]
/// and durable [`SqliteSessionPersistence`].
pub struct LiliaAgentEngine {
    runtime: HostRuntime,
    bundle: AgentPluginBundle,
    persistence: Arc<SqliteSessionPersistence>,
    scope_manager: PluginScopeManager,
    root_scope: ScopeId,
    workspace_root: Option<PathBuf>,
    plugins_root: Option<PathBuf>,
    browser_sessions: Arc<BrowserSessionManager>,
    mounted_context_providers: BTreeSet<String>,
    provider_models: Mutex<BTreeMap<String, String>>,
    turn_timeout: Duration,
    next_task_seq: AtomicU64,
    active_tasks: Mutex<BTreeMap<String, Vec<TaskHandle>>>,
}

impl LiliaAgentEngine {
    pub fn boot(config: LiliaAgentEngineConfig) -> Result<Self, HarnessError> {
        let persistence = Arc::new(SqliteSessionPersistence::open(&config.sessions_db_path)?);
        let sessions = SessionStore::with_persistence(persistence.clone())
            .map_err(|err| HarnessError::Persistence(err.to_string()))?;

        let profiles = if config.profiles.is_empty() {
            LiliaMode::ALL
                .into_iter()
                .map(|mode| {
                    LiliaProfileSpec::default_for_mode(mode)
                        .compile_agent_profile()
                        .map_err(|err| HarnessError::Profile(err.message))
                })
                .collect::<Result<Vec<_>, _>>()?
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
            config.providers.iter().find_map(|provider| match provider {
                LiliaProviderConfig::OpenAi {
                    provider_id,
                    set_as_default: true,
                    ..
                }
                | LiliaProviderConfig::Anthropic {
                    provider_id,
                    set_as_default: true,
                    ..
                } => Some(provider_id.clone()),
                LiliaProviderConfig::Adapter {
                    descriptor,
                    set_as_default: true,
                    ..
                } => Some(descriptor.provider_id.clone()),
                _ => None,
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

        let browser_artifacts_dir = config
            .browser_artifacts_dir
            .clone()
            .unwrap_or_else(|| default_browser_artifacts_dir(&config.sessions_db_path));
        std::fs::create_dir_all(&browser_artifacts_dir)?;
        let browser_sessions = Arc::new(match config.browser_backend.clone() {
            Some(backend) => {
                BrowserSessionManager::with_artifacts_root(backend, &browser_artifacts_dir)
            }
            None => BrowserSessionManager::unavailable_in_dir(&browser_artifacts_dir),
        });
        let browser_enabled = config.active_mode.capabilities().enable_browser;
        let has_workspace = config.workspace_root.is_some() || config.workspace_resolver.is_some();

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
        if browser_enabled {
            for descriptor in lilia_plugin_browser::tool_descriptors() {
                tools
                    .register(descriptor)
                    .map_err(|err| HarnessError::Agent(err.message))?;
            }
        }
        for descriptor in lilia_plugin_ptc::tool_descriptors() {
            tools
                .register(descriptor)
                .map_err(|err| HarnessError::Agent(err.message))?;
        }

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
            mounted_context_providers.insert(CODING_CONTEXT_PROVIDER_ID.to_owned());
        }
        if config.plugins_root.is_some() {
            mounted_context_providers.insert(CREATOR_CONTEXT_PROVIDER_ID.to_owned());
        }
        if browser_enabled {
            mounted_context_providers.insert(BROWSER_CONTEXT_PROVIDER_ID.to_owned());
        }

        for profile in &profiles {
            let effective = filter_profile_context_providers(profile, &mounted_context_providers);
            bundle
                .configure_profile(&effective)
                .map_err(|err| HarnessError::Profile(err.message))?;
        }

        let prompt_tools = bundle.tools.list(AgentToolListRequest::default()).tools;
        if !prompt_tools.is_empty() {
            bundle.context.set_tools(prompt_tools.clone());
        }

        let mut initial_provider_models = BTreeMap::new();
        for provider_cfg in &config.providers {
            let (pid, model_opt, _) = provider_meta(provider_cfg);
            if let Some(model_name) = model_opt {
                initial_provider_models.insert(pid, model_name);
            }
            let provider = build_model_provider(provider_cfg, &prompt_tools)?;
            bundle.model.register(provider);
        }

        let deferred = Arc::new(DeferredHostClient::new("lilia.harness.agent"));
        let client: RuntimeClientRef = deferred.clone();
        let has_plugins_root = config.plugins_root.is_some();
        let has_context_plugins = has_workspace || has_plugins_root || browser_enabled;
        let manifests: Vec<_> = bundle
            .manifests()
            .into_iter()
            .filter(|manifest| {
                !(has_context_plugins
                    && manifest.plugin_id.as_str() == UNINJECTED_CONTEXT_COLLECT_PLUGIN_ID)
            })
            .collect();
        let mut bootstrapper = RuntimeBootstrapper::new();
        for manifest in &manifests {
            bootstrapper.register_manifest(manifest.clone());
        }
        for kind in AgentRuntimeRunner::ALL {
            if has_context_plugins && kind == AgentRuntimeRunner::ContextCollect {
                continue;
            }
            bootstrapper.register_builtin_runner(bundle.runtime_runner(kind, client.clone()));
        }
        bootstrapper.register_async_handler(bundle.model_async_handler());

        let mut enabled_plugins: Vec<_> = manifests
            .iter()
            .map(|manifest| manifest.plugin_id.clone())
            .collect();

        if has_workspace {
            let root_fallback = config
                .workspace_root
                .clone()
                .unwrap_or_else(|| PathBuf::from("."));
            let mut workspace_cfg = WorkspacePluginConfig::new(&root_fallback)
                .with_max_read_bytes(config.max_read_bytes);
            if let Some(resolver) = config.workspace_resolver.as_ref() {
                workspace_cfg = workspace_cfg.with_resolver(Arc::clone(resolver));
            }
            let tools_loaded = lilia_plugin_workspace::tools_plugin(workspace_cfg.clone()).build();
            let context_loaded = lilia_plugin_workspace::context_plugin(workspace_cfg).build();
            enabled_plugins.push(tools_loaded.manifest.plugin_id.clone());
            enabled_plugins.push(context_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(tools_loaded);
            bootstrapper.register_loaded_plugin(context_loaded);

            let mut coding_cfg =
                CodingPluginConfig::new(&root_fallback).with_max_read_bytes(config.max_read_bytes);
            if let Some(resolver) = config.workspace_resolver.as_ref() {
                coding_cfg = coding_cfg.with_resolver(Arc::clone(resolver));
            }
            let coding_tools_loaded = lilia_plugin_coding::tools_plugin(coding_cfg.clone()).build();
            let coding_ctx_loaded = lilia_plugin_coding::context_plugin(coding_cfg).build();
            enabled_plugins.push(coding_tools_loaded.manifest.plugin_id.clone());
            enabled_plugins.push(coding_ctx_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(coding_tools_loaded);
            bootstrapper.register_loaded_plugin(coding_ctx_loaded);

            let mut terminal_cfg = TerminalPluginConfig::new(&root_fallback);
            if let Some(resolver) = config.workspace_resolver.as_ref() {
                terminal_cfg = terminal_cfg.with_resolver(Arc::clone(resolver));
            }
            let terminal_loaded = lilia_plugin_terminal::tools_plugin(terminal_cfg).build();
            enabled_plugins.push(terminal_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(terminal_loaded);
        }

        if let Some(plugins_root) = &config.plugins_root {
            let creator_cfg = CreatorPluginConfig::new(
                plugins_root,
                config.active_mode.as_str(),
                scope_manager.clone(),
                root_scope.clone(),
                bundle.tools.clone(),
                mounted_context_providers.iter().cloned().collect(),
            );
            let creator_tools_loaded =
                lilia_plugin_creator::tools_plugin(creator_cfg.clone()).build();
            let creator_ctx_loaded = lilia_plugin_creator::context_plugin(creator_cfg).build();
            enabled_plugins.push(creator_tools_loaded.manifest.plugin_id.clone());
            enabled_plugins.push(creator_ctx_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(creator_tools_loaded);
            bootstrapper.register_loaded_plugin(creator_ctx_loaded);
        }

        if browser_enabled {
            let browser_tools_loaded =
                lilia_plugin_browser::tools_plugin(Arc::clone(&browser_sessions)).build();
            let browser_ctx_loaded =
                lilia_plugin_browser::context_plugin(Arc::clone(&browser_sessions)).build();
            enabled_plugins.push(browser_tools_loaded.manifest.plugin_id.clone());
            enabled_plugins.push(browser_ctx_loaded.manifest.plugin_id.clone());
            bootstrapper.register_loaded_plugin(browser_tools_loaded);
            bootstrapper.register_loaded_plugin(browser_ctx_loaded);
        }

        let mut ptc_cfg = PtcPluginConfig::new();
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

        let async_executor = TokioAsyncExecutor::new(1, 32, 64, 8 * 1024 * 1024)
            .map_err(|err| HarnessError::Runtime(err.to_string()))?;

        let runtime = bootstrapper
            .into_host_runtime_with_config(
                runtime_profile,
                HostRuntimeConfig {
                    event_driven: true,
                    async_executor: Some(Arc::new(async_executor)),
                    ..HostRuntimeConfig::default()
                },
            )
            .map_err(|err| HarnessError::Runtime(err.to_string()))?;

        deferred
            .bind(runtime.host_context())
            .map_err(|err| HarnessError::Runtime(err.to_string()))?;

        Ok(Self {
            runtime,
            bundle,
            persistence,
            scope_manager,
            root_scope,
            workspace_root: config.workspace_root,
            plugins_root: config.plugins_root,
            browser_sessions,
            mounted_context_providers,
            provider_models: Mutex::new(initial_provider_models),
            turn_timeout: config.turn_timeout,
            next_task_seq: AtomicU64::new(0),
            active_tasks: Mutex::new(BTreeMap::new()),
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
        self.mounted_context_providers.iter().cloned().collect()
    }

    pub fn persistence(&self) -> &SqliteSessionPersistence {
        &self.persistence
    }

    pub fn session_store(&self) -> &SessionStore {
        &self.bundle.sessions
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

    pub fn configure_profile(&self, profile: &AgentRuntimeProfile) -> Result<(), HarnessError> {
        let effective = filter_profile_context_providers(profile, &self.mounted_context_providers);
        self.bundle
            .configure_profile(&effective)
            .map_err(|err| HarnessError::Profile(err.message))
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
        let tools = self
            .bundle
            .tools
            .list(AgentToolListRequest::default())
            .tools;
        let provider = build_model_provider(&cfg, &tools)?;
        self.bundle.model.register(provider);
        if let Ok(mut guard) = self.provider_models.lock() {
            if let Some(model) = model_opt {
                guard.insert(provider_id.clone(), model);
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

    pub fn remove_provider(&self, provider_id: &str) -> Result<bool, HarnessError> {
        let target = provider_id.trim();
        let removed = self.bundle.model.unregister(target);
        if let Ok(mut guard) = self.provider_models.lock() {
            guard.remove(target);
        }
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
        let target = provider_id.trim();
        let registered = self.bundle.model.list_provider_ids();
        if !registered.iter().any(|id| id == target) {
            return Err(HarnessError::Agent(format!(
                "provider `{target}` is not registered"
            )));
        }
        self.bundle.model.set_default_provider(target.to_owned());
        Ok(())
    }

    pub fn default_provider_id(&self) -> Option<String> {
        let registered = self.bundle.model.list_provider_ids();
        let current = self.bundle.model.default_provider();
        if !current.is_empty() && registered.iter().any(|existing| existing == &current) {
            return Some(current);
        }
        registered.into_iter().next()
    }

    pub fn active_default_model(&self) -> Option<String> {
        let provider_id = self.default_provider_id()?;
        self.provider_models
            .lock()
            .ok()
            .and_then(|guard| guard.get(&provider_id).cloned())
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

    pub fn get_session(&self, session_id: &str) -> Result<AgentSession, HarnessError> {
        self.bundle
            .sessions
            .get(AgentSessionGetRequest {
                session_id: session_id.to_owned(),
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn run_turn(&self, mut request: AgentRunRequest) -> Result<AgentRunResult, HarnessError> {
        if request
            .turn_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
        {
            request.turn_id = Some(format!("turn-{}", uuid::Uuid::new_v4()));
        }
        let seq = self.next_task_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let session_label = request
            .session_id
            .as_deref()
            .unwrap_or("ephemeral")
            .to_owned();
        let task_id = format!("lilia-turn:{session_label}:{seq}");
        let payload = serde_json::to_value(request)?;
        let handle = self
            .runtime
            .submit_task(Task::new(task_id, AGENT_RUN_PROTOCOL, payload))
            .map_err(|err| HarnessError::Runtime(err.to_string()))?;

        if let Ok(mut guard) = self.active_tasks.lock() {
            guard
                .entry(session_label.clone())
                .or_default()
                .push(handle.clone());
        }

        let waited = self
            .runtime
            .wait_task_states(vec![handle.clone()], self.turn_timeout)
            .map_err(|err| HarnessError::Runtime(err.to_string()))?
            .into_iter()
            .find_map(|state| state.outcome);

        if let Ok(mut guard) = self.active_tasks.lock()
            && let Some(handles) = guard.get_mut(&session_label)
        {
            handles.retain(|h| h != &handle);
            if handles.is_empty() {
                guard.remove(&session_label);
            }
        }

        let Some(outcome) = waited else {
            let _ = self.runtime.cancel_task(&handle);
            return Err(HarnessError::Runtime("agent turn timed out".into()));
        };

        match outcome {
            TaskOutcome::Completed {
                output: Some(output),
                ..
            } => Ok(serde_json::from_value(output)?),
            TaskOutcome::Completed { output: None, .. } => Err(HarnessError::Agent(
                "agent turn completed without an output payload".into(),
            )),
            TaskOutcome::Failed { error, .. } => Err(HarnessError::Agent(format!(
                "{}: {:?}",
                error.code, error.evidence
            ))),
            TaskOutcome::Cancelled { reason, .. } => Err(HarnessError::Agent(
                reason.unwrap_or_else(|| "agent turn cancelled".into()),
            )),
            other => Err(HarnessError::Agent(format!(
                "agent turn did not complete: {other:?}"
            ))),
        }
    }

    pub fn resolve_approval(
        &self,
        session_id: &str,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
    ) -> Result<AgentRunResult, HarnessError> {
        let session = self.get_session(session_id)?;
        let mut request = AgentRunRequest::new(session.profile_id, Vec::new());
        request.session_id = Some(session_id.to_owned());
        request.turn_id = Some(turn_id.to_owned());
        request.permission_decisions = decisions;
        request.stream = true;
        request.provider_hint = self.default_provider_id();
        request.model = self.active_default_model();
        self.run_turn(request)
    }

    pub fn resolve_interaction(
        &self,
        session_id: &str,
        turn_id: &str,
        resolutions: Vec<InteractionResolution>,
    ) -> Result<AgentRunResult, HarnessError> {
        let session = self.get_session(session_id)?;
        let mut request = AgentRunRequest::new(session.profile_id, Vec::new());
        request.session_id = Some(session_id.to_owned());
        request.turn_id = Some(turn_id.to_owned());
        request.interaction_resolutions = resolutions;
        request.stream = true;
        request.provider_hint = self.default_provider_id();
        request.model = self.active_default_model();
        self.run_turn(request)
    }

    pub fn interrupt_session(&self, session_id: &str) -> Result<bool, HarnessError> {
        let handles = {
            let mut guard = self
                .active_tasks
                .lock()
                .map_err(|_| HarnessError::Runtime("active_tasks lock poisoned".into()))?;
            guard.remove(session_id).unwrap_or_default()
        };
        let mut interrupted = false;
        for handle in handles {
            if self.runtime.cancel_task(&handle).is_ok() {
                interrupted = true;
            }
        }
        Ok(interrupted)
    }

    pub fn trajectory(&self, session_id: &str) -> Result<LiliaTrajectoryView, HarnessError> {
        let session = self.get_session(session_id)?;
        Ok(LiliaTrajectoryView::from_events(
            &session.session_id,
            &session.events,
        ))
    }

    pub fn pending_approvals(
        &self,
        session_id: &str,
    ) -> Result<Vec<PermissionRequest>, HarnessError> {
        let session = self.get_session(session_id)?;
        Ok(pending_approvals_from_events(&session.events))
    }

    pub fn subagents(&self, session_id: &str) -> Result<Vec<SubagentNode>, HarnessError> {
        let session = self.get_session(session_id)?;
        Ok(project_subagent_tree(&session.events))
    }

    pub fn fork_session(
        &self,
        source_session_id: &str,
        target_session_id: &str,
        at_event_sequence: Option<u64>,
    ) -> Result<AgentSession, HarnessError> {
        let Some(seq) = at_event_sequence else {
            return self
                .bundle
                .sessions
                .fork(AgentSessionForkRequest {
                    source_session_id: source_session_id.to_owned(),
                    target_session_id: target_session_id.to_owned(),
                    title: None,
                    through_turn_id: None,
                })
                .map_err(|err| HarnessError::Agent(err.to_string()));
        };

        let source = self.get_session(source_session_id)?;
        if seq == 0 || seq > source.next_event_sequence {
            return Err(HarnessError::Agent(format!(
                "fork event sequence {seq} is out of bounds (max {})",
                source.next_event_sequence
            )));
        }

        if let Some(turn_id) = source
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
                return self
                    .bundle
                    .sessions
                    .fork(AgentSessionForkRequest {
                        source_session_id: source_session_id.to_owned(),
                        target_session_id: target_session_id.to_owned(),
                        title: None,
                        through_turn_id: Some(turn_id.to_owned()),
                    })
                    .map_err(|err| HarnessError::Agent(err.to_string()));
            }
        }

        let events: Vec<_> = source
            .events
            .iter()
            .filter(|env| env.sequence <= seq)
            .cloned()
            .map(|mut env| {
                env.session_id = target_session_id.to_owned();
                env
            })
            .collect();
        let user_turn_count = events
            .iter()
            .filter(|env| matches!(env.event, AgentEvent::UserMessage { .. }))
            .count();

        let messages = slice_messages_for_user_turns(&source.messages, user_turn_count);
        let created = self
            .bundle
            .sessions
            .create(AgentSessionCreateRequest {
                session_id: Some(target_session_id.to_owned()),
                profile_id: source.profile_id.clone(),
                title: source.title.clone(),
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))?;
        if created.turn_count > 0 {
            return Err(HarnessError::Agent(format!(
                "target session `{target_session_id}` already exists"
            )));
        }

        if messages.is_empty() && events.is_empty() {
            return Ok(created);
        }

        self.bundle
            .sessions
            .append(AgentSessionAppendRequest {
                session_id: target_session_id.to_owned(),
                messages,
                events,
                advance_turn: user_turn_count > 0,
            })
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }
}

fn default_browser_artifacts_dir(sessions_db_path: &Path) -> PathBuf {
    sessions_db_path
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("."))
        .join("artifacts")
        .join("browser")
}

fn filter_profile_context_providers(
    profile: &AgentRuntimeProfile,
    mounted: &BTreeSet<String>,
) -> AgentRuntimeProfile {
    let mut filtered = profile.clone();
    filtered
        .context
        .provider_ids
        .retain(|id| mounted.contains(id));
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

fn provider_meta(config: &LiliaProviderConfig) -> (String, Option<String>, bool) {
    match config {
        LiliaProviderConfig::OpenAi {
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
        } => (provider_id.clone(), Some(model.clone()), *set_as_default),
        LiliaProviderConfig::Adapter {
            descriptor,
            set_as_default,
            ..
        } => (
            descriptor.provider_id.clone(),
            descriptor.models.keys().next().cloned(),
            *set_as_default,
        ),
    }
}

fn build_model_provider(
    config: &LiliaProviderConfig,
    tools: &[mutsuki_agent_contracts::AgentToolDescriptor],
) -> Result<Arc<AdapterBackedModelProvider>, HarnessError> {
    match config {
        LiliaProviderConfig::Adapter {
            descriptor,
            adapter,
            ..
        } => {
            AdapterBackedModelProvider::new(descriptor.clone(), Arc::clone(adapter), tools.to_vec())
                .map(Arc::new)
                .map_err(|err| HarnessError::Agent(err.message))
        }
        LiliaProviderConfig::OpenAi {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            ..
        } => {
            let adapter_desc = OpenAiCompatibleAdapter::default_descriptor();
            let adapter: Arc<dyn ModelProtocolAdapter> = Arc::new(
                OpenAiCompatibleAdapter::new(adapter_desc.clone(), Arc::clone(credentials))
                    .map_err(|err| HarnessError::Agent(err.message))?,
            );
            let descriptor = ProviderInstanceDescriptor {
                provider_id: provider_id.clone(),
                adapter_id: adapter_desc.adapter_id,
                endpoint: endpoint.clone(),
                credential: credential.clone(),
                models: BTreeMap::from([(model.clone(), adapter_desc.capability)]),
                headers: BTreeMap::new(),
                compatibility: BTreeMap::from([
                    ("timeout_ms".into(), json!(30_000)),
                    ("max_retries".into(), json!(1)),
                ]),
                remote_execution_allowed: false,
            };
            let provider = AdapterBackedModelProvider::new(descriptor, adapter, tools.to_vec())
                .map_err(|err| HarnessError::Agent(err.message))?;
            Ok(Arc::new(provider))
        }
        LiliaProviderConfig::Anthropic {
            provider_id,
            endpoint,
            model,
            credential,
            credentials,
            ..
        } => {
            let adapter_desc = AnthropicMessagesAdapter::default_descriptor();
            let adapter: Arc<dyn ModelProtocolAdapter> = Arc::new(
                AnthropicMessagesAdapter::new(adapter_desc.clone(), Arc::clone(credentials))
                    .map_err(|err| HarnessError::Agent(err.message))?,
            );
            let descriptor = mutsuki_agent_adapter_anthropic::provider_descriptor(
                provider_id.clone(),
                endpoint,
                credential.clone(),
                model,
            );
            let _ = ModelCapability::default();
            let provider = AdapterBackedModelProvider::new(descriptor, adapter, tools.to_vec())
                .map_err(|err| HarnessError::Agent(err.message))?;
            Ok(Arc::new(provider))
        }
    }
}
