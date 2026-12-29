//! Commands that a project brings along and that run without a request, see
//! `docs/design/project-commands.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use lilia_contracts::{ConversationId, ConversationWorkspace};
use lilia_plugin_extensions::{HookConfigStore, HookScope};
use lilia_plugin_mcp::{McpConfigStore, McpServerConfig};
use lilia_storage::{ProjectCommand, ProjectCommandKind, ProjectConsent, SqliteProductStore};

use crate::conversation_workspace::load_workspace;
use crate::engine::resolve_conversation_id_for_session;
use crate::mcp_directories::WindowWorkspace;
use crate::runtime::project_workspace_sandbox_for_store;
use crate::subagent::SessionWorkspaceOverrides;

/// A command that does not run until the user answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCommandRequest {
    pub command: ProjectCommand,
    /// One of the same name was allowed before.
    pub changed: bool,
    /// What that one ran, if it looks different.
    pub previous: Option<String>,
    /// The user has set up something of the same name, whose place it takes.
    pub replaces: bool,
}

/// The enabled commands in the directory of a window that nobody answered for yet.
pub(crate) fn unanswered(
    lilia_home: &Path,
    workspace: &WindowWorkspace,
) -> Vec<ProjectCommandRequest> {
    let (Some(project), Some(directory)) = (&workspace.project, &workspace.directory) else {
        return Vec::new();
    };
    let consent = ProjectConsent::new(lilia_home, project);
    let servers = McpConfigStore::new(lilia_home, Some(directory.clone()))
        .in_project(Some(project.clone()))
        .load_merged()
        .unwrap_or_default();
    let hook_store = HookConfigStore::new(lilia_home, Some(directory.clone()));
    let hooks = hook_store.project_commands().unwrap_or_default();
    let own_servers = McpConfigStore::new(lilia_home, None)
        .load_merged()
        .unwrap_or_default();
    let own_hooks = hook_store.load_scope(HookScope::Global).unwrap_or_default();
    let replaces = |command: &ProjectCommand| match command.kind {
        ProjectCommandKind::McpServer => own_servers
            .iter()
            .any(|server| server.enabled && server.name == command.id),
        ProjectCommandKind::Hook => own_hooks
            .iter()
            .any(|hook| hook.enabled && hook.id == command.id),
    };
    servers
        .iter()
        .filter(|server| server.enabled)
        .filter_map(McpServerConfig::project_command)
        .chain(hooks)
        .filter(|command| !consent.is_answered(command))
        .map(|command| ProjectCommandRequest {
            changed: consent.is_change(&command),
            previous: consent.previous(&command),
            replaces: replaces(&command),
            command,
        })
        .collect()
}

/// Which project a session belongs to, whose answers also count in its worktrees.
pub(crate) struct SessionProjects {
    pub(crate) workspace_root: Option<PathBuf>,
    pub(crate) store: Option<Arc<SqliteProductStore>>,
    pub(crate) parent_sessions: Option<Arc<RwLock<HashMap<String, String>>>>,
    /// Where subagents work apart from their conversation.
    pub(crate) overrides: SessionWorkspaceOverrides,
}

impl SessionProjects {
    pub(crate) fn of_session(&self, session_id: Option<&str>) -> Option<PathBuf> {
        match session_id.and_then(|session_id| self.conversation(session_id)) {
            Some(conversation) => self.of_conversation(&conversation),
            None => self.workspace_root.clone(),
        }
    }

    /// The project whose directory or worktree this is.
    pub(crate) fn of_directory(&self, directory: &Path) -> Option<PathBuf> {
        let is_here = |path: &Path| path.canonicalize().is_ok_and(|path| path == directory);
        let is_project = self.workspace_root.as_deref().is_some_and(is_here)
            || self.store.as_deref().is_some_and(|store| {
                let projects = store.list_projects().unwrap_or_default();
                projects.iter().any(|project| {
                    project_workspace_sandbox_for_store(store, &project.id)
                        .is_ok_and(|sandbox| is_here(sandbox.root()))
                })
            });
        if is_project {
            return Some(directory.to_path_buf());
        }
        if let Some(session) = self.overrides.session_in(is_here) {
            return self.of_session(Some(&session));
        }
        let conversations = self.store.as_deref()?.list_conversations().ok()?;
        conversations
            .into_iter()
            .find_map(|conversation| match conversation.workspace {
                ConversationWorkspace::Worktree(worktree)
                    if is_here(Path::new(&worktree.directory)) =>
                {
                    Some(worktree.project_directory.into())
                }
                _ => None,
            })
    }

    pub(crate) fn conversation(&self, session_id: &str) -> Option<ConversationId> {
        resolve_conversation_id_for_session(
            self.store.as_deref(),
            self.parent_sessions.as_ref(),
            session_id,
        )
    }

    fn of_conversation(&self, conversation: &ConversationId) -> Option<PathBuf> {
        let store = self.store.as_deref()?;
        if let Ok(ConversationWorkspace::Worktree(worktree)) = load_workspace(store, conversation) {
            return Some(worktree.project_directory.into());
        }
        let project = store.get_conversation(conversation).ok()?.project_id;
        project_workspace_sandbox_for_store(store, &project)
            .ok()
            .map(|sandbox| sandbox.root().to_path_buf())
    }
}
