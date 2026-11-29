use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lilia_contracts::{
    BrowserHostDecision, BrowserHostRequest, BrowserScope, BrowserState, ProductTask, Project,
    ProjectId, TaskId,
};
use lilia_plugin_browser::{BrowserBackend, BrowserHostDecisionReceipt, BrowserSessionManager};
use lilia_plugin_coding::{GitDiffResult, GitStatusSnapshot};
use lilia_plugin_creator::{
    PluginReloadReceipt, PluginValidationReport, RuntimeIntrospection, ScaffoldPluginRequest,
    ScaffoldPluginResult, UserPluginSummary, inspect_runtime as creator_inspect_runtime,
    list_user_plugins as creator_list_user_plugins,
    reload_user_plugin as creator_reload_user_plugin,
    scaffold_user_plugin as creator_scaffold_user_plugin,
    validate_user_plugin as creator_validate_user_plugin,
};
use lilia_plugin_remote::{
    ActivePairingView, PairDeviceInput, PairedDeviceSummary, RemoteBridgeHandle,
    RemoteCommandHandler, RemoteControlManager, RemoteControlStatus, RemoteDispatchEnvelope,
    start_bridge,
};
use lilia_plugin_workspace::WorkspaceSandbox;
use lilia_storage::{LiliaDataPaths, SqliteProductStore};
use mutsuki_agent_contracts::{
    AgentMessage, AgentRunResult, AgentRuntimeProfile, AgentSession, PermissionDecision,
    PermissionRequest,
};
use mutsuki_runtime_host::{PluginLifetime, PluginScopeManager, ScopeId, ScopeSnapshot};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain_views::{DomainSummary, read_domain_summary};
use crate::engine::{
    DEFAULT_MAX_WORKSPACE_READ_BYTES, LiliaAgentEngine, LiliaAgentEngineConfig, LiliaProviderConfig,
};
use crate::mode::{LiliaMode, LiliaModeCapabilities, LiliaProfileSpec};
use crate::profile_store::{load_all_profile_specs, load_profile_spec, save_profile_spec};
use crate::provider_config::{
    LiliaProviderProfile, load_provider_profiles, profile_to_provider_config,
    save_provider_profile as persist_provider_profile,
};
use crate::remote_bridge::{HarnessRemoteCommandHandler, RemoteBridgeServer, SharedHarnessMode};
use crate::session_store::SqliteSessionPersistence;
use crate::subagent::SubagentNode;
use crate::task_bridge::LiliaTaskBridge;
use crate::trajectory::LiliaTrajectoryView;

#[derive(Debug, Error)]
pub enum HarnessError {
    #[error("storage error: {0}")]
    Storage(#[from] lilia_contracts::ProductError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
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
    #[error("creator plugin error: {0}")]
    Creator(#[from] lilia_plugin_creator::CreatorError),
    #[error("browser plugin error: {0}")]
    Browser(#[from] lilia_plugin_browser::BrowserError),
    #[error("remote plugin error: {0}")]
    Remote(#[from] lilia_plugin_remote::RemoteError),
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
}

impl Default for LiliaHarnessOptions {
    fn default() -> Self {
        Self {
            workspace_root: None,
            providers: Vec::new(),
            default_provider_id: None,
            max_read_bytes: DEFAULT_MAX_WORKSPACE_READ_BYTES,
            browser_backend: None,
        }
    }
}

/// Product Harness authority backed by Mutsuki `PluginScopeManager`, [`SqliteProductStore`], and [`LiliaAgentEngine`].
pub struct LiliaHarnessRuntime {
    paths: LiliaDataPaths,
    product_store: Arc<SqliteProductStore>,
    scope_manager: PluginScopeManager,
    root_scope: ScopeId,
    active_mode: LiliaMode,
    active_spec: LiliaProfileSpec,
    active_profile: AgentRuntimeProfile,
    shared_mode: Arc<Mutex<SharedHarnessMode>>,
    engine: Arc<LiliaAgentEngine>,
    remote_manager: Arc<RemoteControlManager>,
}

impl LiliaHarnessRuntime {
    /// Opens `LILIA_HOME`, initializes `product.db`, boots [`LiliaAgentEngine`] with `sessions.sqlite3`,
    /// and activates the initial Mutsuki plugin scope.
    pub fn open(paths: LiliaDataPaths, initial_mode: LiliaMode) -> Result<Self, HarnessError> {
        Self::open_with_options(paths, initial_mode, LiliaHarnessOptions::default())
    }

    pub fn open_with_options(
        paths: LiliaDataPaths,
        initial_mode: LiliaMode,
        options: LiliaHarnessOptions,
    ) -> Result<Self, HarnessError> {
        paths.ensure_layout()?;
        let plugins_dir = paths.home().join("plugins");
        let ptc_artifacts_dir = paths.product_artifacts_root().join("ptc");
        let browser_artifacts_dir = paths.product_artifacts_root().join("browser");
        let remote_dir = paths.home().join("remote");
        std::fs::create_dir_all(&plugins_dir)?;
        std::fs::create_dir_all(&ptc_artifacts_dir)?;
        std::fs::create_dir_all(&browser_artifacts_dir)?;
        std::fs::create_dir_all(&remote_dir)?;

        let product_store = Arc::new(SqliteProductStore::open(paths.product_db())?);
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
        let compiled_profiles = all_specs
            .iter()
            .map(|spec| {
                spec.compile_agent_profile()
                    .map_err(|err| HarnessError::Profile(err.message))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let mut providers = options.providers;
        if providers.is_empty() {
            for profile in load_provider_profiles(&paths)? {
                if let Ok(Some(cfg)) = profile_to_provider_config(&profile) {
                    providers.push(cfg);
                }
            }
        }

        let mut engine_cfg =
            LiliaAgentEngineConfig::new(SqliteSessionPersistence::default_path(&paths));
        engine_cfg.workspace_root = options.workspace_root;
        engine_cfg.plugins_root = Some(plugins_dir);
        engine_cfg.ptc_artifacts_dir = Some(ptc_artifacts_dir);
        engine_cfg.browser_artifacts_dir = Some(browser_artifacts_dir);
        engine_cfg.browser_backend = options.browser_backend;
        engine_cfg.active_mode = initial_mode;
        engine_cfg.scope_manager = Some(scope_manager.clone());
        engine_cfg.root_scope = Some(root_scope.clone());
        engine_cfg.max_read_bytes = options.max_read_bytes;
        engine_cfg.profiles = compiled_profiles;
        engine_cfg.default_model = Some(active_spec.model_id.clone());
        engine_cfg.providers = providers;
        engine_cfg.default_provider_id = options.default_provider_id;
        engine_cfg.turn_timeout = Duration::from_secs(120);
        let engine = Arc::new(LiliaAgentEngine::boot(engine_cfg)?);

        let shared_mode = Arc::new(Mutex::new(SharedHarnessMode {
            active_mode: initial_mode,
            profile_id: active_profile.profile_id.clone(),
            default_permission_mode: initial_mode.capabilities().default_permission_mode,
        }));

        Ok(Self {
            paths,
            product_store,
            scope_manager,
            root_scope,
            active_mode: initial_mode,
            active_spec,
            active_profile,
            shared_mode,
            engine,
            remote_manager,
        })
    }

    pub fn open_in_dir(home: &Path, initial_mode: LiliaMode) -> Result<Self, HarnessError> {
        Self::open(LiliaDataPaths::from_home(home), initial_mode)
    }

    pub fn paths(&self) -> &LiliaDataPaths {
        &self.paths
    }

    pub fn product_store(&self) -> &SqliteProductStore {
        &self.product_store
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
        let compiled = spec
            .compile_agent_profile()
            .map_err(|err| HarnessError::Profile(err.message))?;
        self.engine.configure_profile(&compiled)?;
        self.active_mode = mode;
        self.active_spec = spec;
        if let Ok(mut guard) = self.shared_mode.lock() {
            guard.active_mode = mode;
            guard.profile_id = compiled.profile_id.clone();
            guard.default_permission_mode = mode.capabilities().default_permission_mode;
        }
        self.active_profile = compiled;
        Ok(())
    }

    pub fn save_profile_override(
        &mut self,
        spec: LiliaProfileSpec,
    ) -> Result<PathBuf, HarnessError> {
        let path = save_profile_spec(&self.paths, &spec)?;
        let compiled = spec
            .compile_agent_profile()
            .map_err(|err| HarnessError::Profile(err.message))?;
        self.engine.configure_profile(&compiled)?;
        if spec.mode == self.active_mode() {
            self.active_spec = spec;
            if let Ok(mut guard) = self.shared_mode.lock() {
                guard.profile_id = compiled.profile_id.clone();
            }
            self.active_profile = compiled;
        }
        Ok(path)
    }

    pub fn task_bridge(&self) -> LiliaTaskBridge<'_> {
        let (profile_id, permission_mode) = self
            .shared_mode
            .lock()
            .map(|guard| (guard.profile_id.clone(), guard.default_permission_mode))
            .unwrap_or_else(|_| {
                (
                    self.active_profile.profile_id.clone(),
                    self.capabilities().default_permission_mode,
                )
            });
        LiliaTaskBridge::new(
            self.product_store.as_ref(),
            self.engine.as_ref(),
            profile_id,
            permission_mode,
        )
    }

    pub fn create_project(
        &self,
        name: &str,
        workspace_path: Option<&str>,
    ) -> Result<Project, HarnessError> {
        self.task_bridge().create_project(name, workspace_path)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, HarnessError> {
        self.task_bridge().list_projects()
    }

    pub fn create_task(
        &self,
        project_id: Option<&ProjectId>,
        title: &str,
    ) -> Result<ProductTask, HarnessError> {
        self.task_bridge().create_task(project_id, title)
    }

    pub fn list_tasks(&self) -> Result<Vec<ProductTask>, HarnessError> {
        self.task_bridge().list_tasks()
    }

    pub fn ensure_task_session(&self, task_id: &TaskId) -> Result<AgentSession, HarnessError> {
        self.task_bridge().ensure_task_session(task_id)
    }

    pub fn run_task_prompt(
        &self,
        task_id: &TaskId,
        prompt: &str,
    ) -> Result<AgentRunResult, HarnessError> {
        self.task_bridge().run_task_prompt(task_id, prompt)
    }

    pub fn submit_task_approval(
        &self,
        task_id: &TaskId,
        turn_id: &str,
        decisions: Vec<PermissionDecision>,
    ) -> Result<AgentRunResult, HarnessError> {
        self.task_bridge()
            .submit_task_approval(task_id, turn_id, decisions)
    }

    pub fn task_trajectory(&self, task_id: &TaskId) -> Result<LiliaTrajectoryView, HarnessError> {
        self.task_bridge().task_trajectory(task_id)
    }

    pub fn task_messages(&self, task_id: &TaskId) -> Result<Vec<AgentMessage>, HarnessError> {
        self.task_bridge().task_messages(task_id)
    }

    pub fn has_registered_provider(&self) -> bool {
        self.engine.has_registered_provider()
    }

    pub fn task_pending_approvals(
        &self,
        task_id: &TaskId,
    ) -> Result<Vec<PermissionRequest>, HarnessError> {
        self.task_bridge().task_pending_approvals(task_id)
    }

    pub fn save_provider_profile(
        &self,
        profile: LiliaProviderProfile,
    ) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        persist_provider_profile(&self.paths, profile)
    }

    pub fn list_provider_profiles(&self) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        load_provider_profiles(&self.paths)
    }

    pub fn workspace_git_status(
        &self,
        project_id: &ProjectId,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = self.project_workspace_sandbox(project_id)?;
        lilia_plugin_coding::git_status(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn workspace_git_diff(
        &self,
        project_id: &ProjectId,
    ) -> Result<GitDiffResult, HarnessError> {
        let sandbox = self.project_workspace_sandbox(project_id)?;
        lilia_plugin_coding::git_diff(&sandbox).map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn task_subagents(&self, task_id: &TaskId) -> Result<Vec<SubagentNode>, HarnessError> {
        self.task_bridge().task_subagents(task_id)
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

    pub async fn start_remote_bridge_async(
        &self,
        addr: SocketAddr,
    ) -> Result<RemoteBridgeHandle, HarnessError> {
        let handler: Arc<dyn RemoteCommandHandler> = self.remote_handler();
        Ok(start_bridge(addr, Arc::clone(&self.remote_manager), handler).await?)
    }

    pub fn inspect_runtime(&self) -> Result<RuntimeIntrospection, HarnessError> {
        let mounted = self.engine.mounted_context_providers();
        Ok(creator_inspect_runtime(
            self.active_mode().as_str(),
            &self.scope_manager,
            self.engine.tool_registry(),
            &mounted,
            &self.plugins_dir(),
        )?)
    }

    pub fn list_user_plugins(&self) -> Result<Vec<UserPluginSummary>, HarnessError> {
        Ok(creator_list_user_plugins(&self.plugins_dir())?)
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

    pub fn scaffold_user_plugin(
        &self,
        request: ScaffoldPluginRequest,
    ) -> Result<ScaffoldPluginResult, HarnessError> {
        Ok(creator_scaffold_user_plugin(&self.plugins_dir(), &request)?)
    }

    pub fn reload_user_plugin(&self, plugin_id: &str) -> Result<PluginReloadReceipt, HarnessError> {
        Ok(creator_reload_user_plugin(
            &self.scope_manager,
            &self.root_scope,
            &self.plugins_dir(),
            plugin_id,
        )?)
    }

    fn project_workspace_sandbox(
        &self,
        project_id: &ProjectId,
    ) -> Result<WorkspaceSandbox, HarnessError> {
        let project = self.product_store.get_project(project_id)?;
        let workspace_path = project
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .or_else(|| {
                project
                    .git_workspace
                    .as_ref()
                    .and_then(|git| git.worktree_path.as_deref())
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
            })
            .ok_or_else(|| {
                HarnessError::Agent(format!(
                    "project `{}` does not define a workspace_path",
                    project.id.as_str()
                ))
            })?;
        WorkspaceSandbox::new(workspace_path).map_err(|err| HarnessError::Agent(err.to_string()))
    }

    pub fn scope_snapshots(&self) -> Vec<ScopeSnapshot> {
        self.scope_manager.snapshots()
    }

    pub fn status(&self) -> Result<LiliaHarnessStatus, HarnessError> {
        let projects = self.product_store.list_projects()?;
        let tasks = self.product_store.list_tasks()?;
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
            task_count: tasks.len(),
        })
    }
}
