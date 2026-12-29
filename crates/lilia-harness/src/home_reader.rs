//! Reading a `LILIA_HOME` that another process may be writing.

use std::collections::HashMap;
use std::path::PathBuf;

use lilia_contracts::{ConversationId, ProductConversation, Project, ProjectId};
use lilia_plugin_browser::BrowserSessionManager;
use lilia_plugin_coding::GitStatusSnapshot;
use lilia_plugin_creator::{
    PluginValidationReport, UserPluginSummary, list_user_plugins, validate_user_plugin,
};
use lilia_plugin_remote::{RemoteControlManager, RemoteControlStatus};
use lilia_storage::{
    LiliaDataPaths, MigrationRunRecord, PluginRecord, SqliteProductStore, list_migration_runs,
};
use mutsuki_agent_contracts::AgentSession;
use serde::Serialize;

use crate::HarnessError;
use crate::mode::LiliaMode;
use crate::profile_store::load_profile_spec;
use crate::provider_config::{LiliaProviderProfile, load_provider_profiles};
use crate::run_state::{ConversationRunState, imported_state, reported_status};
use crate::runtime::project_workspace_sandbox_for_store;
use crate::session_store::SqliteSessionPersistence;
use crate::subagent::{SubagentNode, project_subagent_tree};
use crate::trajectory::LiliaTrajectoryView;

/// What is stored in a home. A running runtime reports its live state through
/// [`crate::LiliaHarnessStatus`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LiliaHomeStatus {
    pub home_dir: String,
    pub product_db: String,
    pub active_mode: LiliaMode,
    pub profile_id: String,
    pub project_count: usize,
    pub task_count: usize,
}

/// A stored conversation and the status phones show for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportedConversation {
    pub conversation: ProductConversation,
    pub status: &'static str,
}

/// Stored state of a home, read without a [`lilia_storage::HomeWriter`].
///
/// It migrates and repairs nothing, and starts no agent, plugin or MCP server. A home that was
/// never opened reads as empty.
pub struct LiliaHomeReader {
    paths: LiliaDataPaths,
    product_store: SqliteProductStore,
}

impl LiliaHomeReader {
    pub fn open(paths: LiliaDataPaths) -> Result<Self, HarnessError> {
        let product_store = if paths.product_db().exists() {
            SqliteProductStore::open_read_only(&paths)?
        } else {
            SqliteProductStore::open_in_memory()?
        };
        Ok(Self {
            paths,
            product_store,
        })
    }

    pub fn status(&self, mode: LiliaMode) -> Result<LiliaHomeStatus, HarnessError> {
        let profile = load_profile_spec(&self.paths, mode)?
            .compile_agent_profile()
            .map_err(|err| HarnessError::Profile(err.message))?;
        Ok(LiliaHomeStatus {
            home_dir: self.paths.home().display().to_string(),
            product_db: self.paths.product_db().display().to_string(),
            active_mode: mode,
            profile_id: profile.profile_id,
            project_count: self.list_projects()?.len(),
            task_count: self.product_store.list_conversations()?.len(),
        })
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, HarnessError> {
        Ok(self.product_store.list_projects()?)
    }

    /// Each `status` comes from the session log. A turn whose process died reads as running until a
    /// runtime opens the home.
    pub fn list_conversations(&self) -> Result<Vec<ReportedConversation>, HarnessError> {
        let mut sessions = HashMap::new();
        for binding in self.product_store.list_all_bindings()? {
            sessions
                .entry(binding.conversation_id)
                .or_insert(binding.agent_session);
        }
        let store = if sessions.is_empty() {
            None
        } else {
            Some(SqliteSessionPersistence::open_read_only(&self.paths)?)
        };
        let mut reported = Vec::new();
        for conversation in self.product_store.list_conversations()? {
            let state = if conversation.interrupted_at.is_some() {
                Some(ConversationRunState::Failed)
            } else {
                // One unreadable session does not hide the other conversations.
                let stored = store
                    .as_ref()
                    .zip(sessions.get(&conversation.id))
                    .map(|(store, session)| store.load_session(session.as_str()));
                match stored {
                    Some(Err(_)) => Some(ConversationRunState::Failed),
                    Some(Ok(Some(session))) => ConversationRunState::from_session(&session),
                    Some(Ok(None)) | None => None,
                }
                .or_else(|| imported_state(&conversation))
            };
            reported.push(ReportedConversation {
                status: reported_status(state),
                conversation,
            });
        }
        Ok(reported)
    }

    pub fn list_migration_runs(&self) -> Result<Vec<MigrationRunRecord>, HarnessError> {
        Ok(list_migration_runs(&self.product_store)?)
    }

    pub fn list_provider_profiles(&self) -> Result<Vec<LiliaProviderProfile>, HarnessError> {
        load_provider_profiles(&self.paths)
    }

    pub fn workspace_git_status(
        &self,
        project_id: &ProjectId,
    ) -> Result<GitStatusSnapshot, HarnessError> {
        let sandbox = project_workspace_sandbox_for_store(&self.product_store, project_id)?;
        lilia_plugin_coding::git_status(&sandbox)
            .map_err(|err| HarnessError::Agent(err.to_string()))
    }

    /// Events and metrics as persisted. Context-window telemetry needs a running engine and is
    /// left unset.
    pub fn conversation_trajectory(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<LiliaTrajectoryView, HarnessError> {
        Ok(match self.conversation_session(conversation_id)? {
            Some(session) => LiliaTrajectoryView::from_events(&session.session_id, &session.events),
            None => LiliaTrajectoryView::empty(format!("unbound:{}", conversation_id.as_str())),
        })
    }

    pub fn conversation_subagents(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<SubagentNode>, HarnessError> {
        Ok(self
            .conversation_session(conversation_id)?
            .map(|session| project_subagent_tree(&session.events))
            .unwrap_or_default())
    }

    fn conversation_session(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Option<AgentSession>, HarnessError> {
        let _ = self.product_store.get_conversation(conversation_id)?;
        let bindings = self
            .product_store
            .list_bindings_for_conversation(conversation_id)?;
        let Some(binding) = bindings.first() else {
            return Ok(None);
        };
        let session_id = binding.agent_session.as_str();
        SqliteSessionPersistence::open_read_only(&self.paths)?
            .load_session(session_id)?
            .map(Some)
            .ok_or_else(|| {
                HarnessError::Persistence(format!("session `{session_id}` is not stored"))
            })
    }

    pub fn list_user_plugins(&self) -> Result<Vec<UserPluginSummary>, HarnessError> {
        let record = PluginRecord::read_only(&self.paths);
        Ok(list_user_plugins(&self.plugins_dir(), &record)?)
    }

    pub fn validate_user_plugin(
        &self,
        plugin_id: &str,
    ) -> Result<PluginValidationReport, HarnessError> {
        Ok(validate_user_plugin(&self.plugins_dir(), plugin_id)?)
    }

    pub fn remote_status(&self) -> Result<RemoteControlStatus, HarnessError> {
        Ok(RemoteControlManager::stored_status(
            self.paths.home().join("remote"),
        )?)
    }

    /// Detects the installed browser without starting it.
    pub fn browser_sessions(&self) -> BrowserSessionManager {
        BrowserSessionManager::native_or_unavailable_with_profile(
            self.paths.product_artifacts_root().join("browser"),
            Some(self.paths.home().join("browser-profile")),
        )
    }

    fn plugins_dir(&self) -> PathBuf {
        self.paths.home().join("plugins")
    }
}
