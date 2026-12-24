//! One set of MCP servers per directory in use, see `docs/design/mcp-directories.md`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use lilia_contracts::ConversationId;
use lilia_plugin_mcp::{
    McpConfigStore, McpManager, McpServerConfig, McpStartHistory, ToolsChangedCallback,
};
use lilia_plugin_workspace::WorkspaceResolver;
use lilia_storage::ProjectConsent;
use mutsuki_agent_contracts::{AgentToolDescriptor, ToolSideEffect};

use crate::project_commands::SessionProjects;

/// How long a run waits for servers. One that takes longer still starts, and its tools appear then.
const RUN_WAIT: Duration = Duration::from_secs(10);

/// What a window shows: the directory of its conversation and the project it belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowWorkspace {
    pub window: u64,
    pub project: Option<PathBuf>,
    pub directory: Option<PathBuf>,
}

/// Where servers run, and the project whose answers count there. Without one, none of a project
/// runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct McpPlace {
    directory: Option<PathBuf>,
    project: Option<PathBuf>,
}

impl McpPlace {
    pub(crate) fn new(directory: Option<PathBuf>, project: Option<PathBuf>) -> Self {
        let canonical = |path: PathBuf| path.canonicalize().unwrap_or(path);
        Self {
            directory: directory.map(canonical),
            project: project.map(canonical),
        }
    }

    pub(crate) fn of_window(workspace: &WindowWorkspace) -> Self {
        Self::new(workspace.directory.clone(), workspace.project.clone())
    }
}

/// Who keeps the servers of a directory running.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum McpUser {
    Window(u64),
    /// Until its turn has ended and nothing waits for the user any more.
    Conversation(ConversationId),
    /// A subagent, a prompt that is being put together, or a change in the settings.
    Work(String),
}

pub(crate) struct McpSources {
    pub(crate) lilia_home: PathBuf,
    pub(crate) resolver: Option<Arc<dyn WorkspaceResolver>>,
    pub(crate) projects: Arc<SessionProjects>,
}

pub(crate) struct McpDirectories {
    itself: Weak<Self>,
    sources: McpSources,
    /// Runs the global servers, which all directories have in common, from their first use on.
    shared: Arc<McpManager>,
    state: Mutex<State>,
    /// The tools the profiles know, and how to tell them about others.
    published: Mutex<Vec<AgentToolDescriptor>>,
    tools_changed: Mutex<Option<ToolsChangedCallback>>,
}

#[derive(Default)]
struct State {
    servers: BTreeMap<Option<PathBuf>, DirectoryServers>,
    /// Without users, until the last process is gone.
    ending: Vec<(Option<PathBuf>, Arc<McpManager>)>,
    histories: HashMap<Option<PathBuf>, Arc<McpStartHistory>>,
    windows: BTreeMap<u64, McpPlace>,
    current_window: u64,
    removing: Vec<PathBuf>,
    /// Conversations whose run has not begun yet, because servers start, and whether it still may.
    awaiting: Vec<(ConversationId, bool)>,
    /// The failed servers each conversation knows about.
    told: HashMap<ConversationId, Vec<McpServerConfig>>,
}

struct DirectoryServers {
    manager: Arc<McpManager>,
    users: HashSet<McpUser>,
}

impl State {
    fn leave(&mut self, user: &McpUser) {
        for servers in self.servers.values_mut() {
            servers.users.remove(user);
        }
    }

    /// All servers in `root` or below it, also those that are ending.
    fn take_below(&mut self, root: &Path) -> Vec<Arc<McpManager>> {
        let is_below =
            |key: &Option<PathBuf>| key.as_ref().is_some_and(|path| path.starts_with(root));
        let below: Vec<_> = self
            .servers
            .keys()
            .filter(|key| is_below(key))
            .cloned()
            .collect();
        self.histories.retain(|key, _| !is_below(key));
        below
            .iter()
            .filter_map(|key| self.servers.remove(key))
            .map(|servers| servers.manager)
            .chain(
                self.ending
                    .iter()
                    .filter(|(key, _)| is_below(key))
                    .map(|(_, manager)| Arc::clone(manager)),
            )
            .collect()
    }
}

impl McpDirectories {
    pub(crate) fn new(sources: McpSources) -> Arc<Self> {
        let root = sources.projects.workspace_root.clone();
        let place = McpPlace::new(root.clone(), root);
        Arc::new_cyclic(|itself| {
            let shared = McpManager::new(McpConfigStore::new(&sources.lilia_home, None));
            shared.set_tools_changed_callback(publisher(itself));
            Self {
                itself: itself.clone(),
                sources,
                shared: Arc::new(shared),
                state: Mutex::new(State {
                    windows: BTreeMap::from([(0, place)]),
                    ..State::default()
                }),
                published: Mutex::default(),
                tools_changed: Mutex::default(),
            }
        })
    }

    /// `callback` makes the profiles offer the tools of [`Self::tool_descriptors`].
    pub(crate) fn set_tools_changed_callback(&self, callback: ToolsChangedCallback) {
        *lock(&self.tools_changed) = Some(callback);
    }

    /// The place of the conversation or subagent behind `session_id`.
    pub(crate) fn place_of_session(&self, session_id: &str) -> McpPlace {
        let directory = self
            .sources
            .resolver
            .as_ref()
            .and_then(|resolver| resolver.resolve_workspace(Some(session_id)).ok())
            .map(|sandbox| sandbox.root().to_path_buf());
        McpPlace::new(
            directory,
            self.sources.projects.of_session(Some(session_id)),
        )
    }

    /// The servers a session may use; without a session those of the window used last.
    pub(crate) fn of_session(&self, session_id: Option<&str>) -> Option<Arc<McpManager>> {
        let Some(session_id) = session_id.map(str::trim).filter(|id| !id.is_empty()) else {
            let state = lock(&self.state);
            let place = state.windows.get(&state.current_window)?;
            return state
                .servers
                .get(&place.directory)
                .map(|servers| Arc::clone(&servers.manager));
        };
        let directory = self.place_of_session(session_id).directory;
        self.of_directory(directory.as_deref())
    }

    pub(crate) fn of_directory(&self, directory: Option<&Path>) -> Option<Arc<McpManager>> {
        lock(&self.state)
            .servers
            .get(&directory.map(Path::to_path_buf))
            .map(|servers| Arc::clone(&servers.manager))
    }

    /// The servers that sent a form with this `directory`.
    pub(crate) fn asking(&self, directory: Option<&Path>) -> Option<Arc<McpManager>> {
        match directory {
            None => Some(Arc::clone(&self.shared)),
            directory => self.of_directory(directory),
        }
    }

    /// Records what `workspace.window` shows and makes it the window used last. Returns whether it
    /// shows something else than before, so that the servers need [`Self::reconcile`].
    pub(crate) fn show(&self, workspace: &WindowWorkspace) -> bool {
        let place = McpPlace::of_window(workspace);
        let mut state = lock(&self.state);
        let changed = state.windows.get(&workspace.window) != Some(&place);
        state.current_window = workspace.window;
        state.windows.insert(workspace.window, place.clone());
        self.enter(&mut state, McpUser::Window(workspace.window), place);
        changed
    }

    pub(crate) fn close_window(&self, window: u64) {
        {
            let mut state = lock(&self.state);
            state.windows.remove(&window);
            state.leave(&McpUser::Window(window));
            if state.current_window == window
                && let Some(other) = state.windows.keys().next().copied()
            {
                state.current_window = other;
            }
        }
        self.end_unused();
    }

    /// The directory and the project of the window used last.
    pub(crate) fn current_window(&self) -> WindowWorkspace {
        let state = lock(&self.state);
        let place = state
            .windows
            .get(&state.current_window)
            .cloned()
            .unwrap_or_default();
        WindowWorkspace {
            window: state.current_window,
            project: place.project,
            directory: place.directory,
        }
    }

    /// Brings the servers of `place` in line with their configuration if it is in use, and waits
    /// for them.
    pub(crate) fn reconcile(&self, place: &McpPlace) {
        if let Some(manager) = self.of_directory(place.directory.as_deref()) {
            manager.reconcile();
        }
        self.end_unused();
        self.publish_tools();
    }

    /// The servers of `place`, whether they run or not, for as long as the result exists.
    pub(crate) fn hold(&self, place: McpPlace) -> HeldServers {
        let user = McpUser::Work(format!("settings:{}", uuid::Uuid::new_v4()));
        HeldServers {
            manager: self.enter(&mut lock(&self.state), user.clone(), place),
            directories: self.itself.clone(),
            user,
        }
    }

    /// Starts the servers of `place` for `user`, unless they run already, and waits a while.
    pub(crate) fn start(
        &self,
        user: McpUser,
        place: McpPlace,
        cancelled: &dyn Fn() -> bool,
    ) -> Arc<McpManager> {
        let manager = self.enter(&mut lock(&self.state), user, place);
        let deadline = Instant::now() + RUN_WAIT;
        // Ending the servers that changed takes a while too.
        let starting = std::thread::spawn({
            let manager = Arc::clone(&manager);
            move || manager.ensure_started()
        });
        while !starting.is_finished() && !cancelled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        manager.wait_started(Some(left), cancelled);
        self.publish_tools();
        manager
    }

    /// Starts the servers a run of `conversation` needs. Returns whether the run can begin.
    pub(crate) fn start_for_run(
        &self,
        conversation: &ConversationId,
        session_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        lock(&self.state)
            .awaiting
            .push((conversation.clone(), true));
        let user = McpUser::Conversation(conversation.clone());
        self.start(user, self.place_of_session(session_id), cancelled);
        let mut state = lock(&self.state);
        let index = state.awaiting.iter().position(|(id, _)| id == conversation);
        let wanted = index.is_none_or(|index| state.awaiting.swap_remove(index).1);
        wanted && !cancelled()
    }

    /// The servers `conversation` should have but that failed, unless it was told before.
    pub(crate) fn news_of_failures(
        &self,
        conversation: &ConversationId,
        session_id: &str,
    ) -> Vec<String> {
        let failed = self
            .of_session(Some(session_id))
            .map(|manager| manager.failed_servers())
            .unwrap_or_default();
        let told = lock(&self.state)
            .told
            .insert(conversation.clone(), failed.clone())
            .unwrap_or_default();
        failed
            .into_iter()
            .filter(|config| !told.contains(config))
            .map(|config| config.name)
            .collect()
    }

    /// Keeps a run of `conversation` that still waits for servers from beginning. Returns whether
    /// there is one.
    pub(crate) fn cancel_awaiting(&self, conversation: &ConversationId) -> bool {
        let mut state = lock(&self.state);
        let mut found = false;
        for (id, wanted) in &mut state.awaiting {
            if id == conversation {
                *wanted = false;
                found = true;
            }
        }
        found
    }

    /// Asks the servers of a session something before its turn starts.
    pub(crate) fn ask<T>(&self, session_id: &str, ask: impl FnOnce(&McpManager) -> T) -> T {
        let user = McpUser::Work(format!("prompt:{}", uuid::Uuid::new_v4()));
        let place = self.place_of_session(session_id);
        let manager = self.start(user.clone(), place, &|| false);
        let answer = ask(&manager);
        // The turn that follows needs the servers, so they are not ended here.
        lock(&self.state).leave(&user);
        answer
    }

    /// Lets go of `user`, unless it is `busy` again by now.
    pub(crate) fn leave(&self, user: &McpUser, busy: impl FnOnce() -> bool) {
        {
            let mut state = lock(&self.state);
            if busy() {
                return;
            }
            state.leave(user);
        }
        self.end_unused();
    }

    fn enter(&self, state: &mut State, user: McpUser, place: McpPlace) -> Arc<McpManager> {
        let elsewhere = state
            .servers
            .iter()
            .any(|(key, servers)| *key != place.directory && servers.users.contains(&user));
        if elsewhere {
            state.leave(&user);
        }
        let removing = place
            .directory
            .as_ref()
            .is_some_and(|path| state.removing.iter().any(|root| path.starts_with(root)));
        if !state.servers.contains_key(&place.directory) {
            let servers = DirectoryServers {
                manager: self.manager(state, &place),
                users: HashSet::new(),
            };
            state.servers.insert(place.directory.clone(), servers);
        }
        let servers = state
            .servers
            .get_mut(&place.directory)
            .expect("inserted above");
        if removing {
            servers.manager.stop();
        }
        servers.users.insert(user);
        Arc::clone(&servers.manager)
    }

    fn manager(&self, state: &mut State, place: &McpPlace) -> Arc<McpManager> {
        let home = &self.sources.lilia_home;
        let store =
            McpConfigStore::new(home, place.directory.clone()).in_project(place.project.clone());
        let history = state.histories.entry(place.directory.clone()).or_default();
        let predecessors = state
            .ending
            .iter()
            .filter(|(key, _)| *key == place.directory)
            .map(|(_, manager)| Arc::clone(manager))
            .collect();
        let mut manager = McpManager::new(store)
            .with_shared(Arc::clone(&self.shared))
            .with_history(Arc::clone(history))
            .after(predecessors);
        if let Some(project) = &place.project {
            manager = manager.with_consent(ProjectConsent::new(home, project));
        }
        manager.set_tools_changed_callback(publisher(&self.itself));
        Arc::new(manager)
    }

    /// Ends the servers nobody uses. Takes a moment, for which nobody waits here.
    fn end_unused(&self) {
        let Some(itself) = self.itself.upgrade() else {
            return;
        };
        let unused: Vec<_> = {
            let mut state = lock(&self.state);
            let keys: Vec<_> = state
                .servers
                .iter()
                .filter(|(_, servers)| servers.users.is_empty())
                .map(|(key, _)| key.clone())
                .collect();
            let unused: Vec<_> = keys
                .into_iter()
                .filter_map(|key| {
                    let servers = state.servers.remove(&key)?;
                    Some((key, servers.manager))
                })
                .collect();
            state.ending.extend(unused.iter().cloned());
            unused
        };
        if unused.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            itself.publish_tools();
            for (_, manager) in &unused {
                manager.stop();
                lock(&itself.state)
                    .ending
                    .retain(|(_, ending)| !Arc::ptr_eq(ending, manager));
            }
        });
    }

    /// Ends all servers in `root` or below it. None starts there until the result is dropped.
    pub(crate) fn clear_for_removal(&self, root: &Path) -> DirectoryRemoval {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let managers = {
            let mut state = lock(&self.state);
            state.removing.push(root.clone());
            state.take_below(&root)
        };
        for manager in managers {
            manager.stop();
        }
        self.publish_tools();
        DirectoryRemoval {
            directories: self.itself.clone(),
            root,
        }
    }

    pub(crate) fn all(&self) -> Vec<Arc<McpManager>> {
        lock(&self.state)
            .servers
            .values()
            .map(|servers| &servers.manager)
            .chain([&self.shared])
            .map(Arc::clone)
            .collect()
    }

    /// The conversations that may have caused a form of the servers in `directory`. One of a
    /// global server has none, and may belong to any of them.
    pub(crate) fn conversations_in(&self, directory: Option<&Path>) -> Vec<ConversationId> {
        lock(&self.state)
            .servers
            .iter()
            .filter(|(key, _)| directory.is_none() || key.as_deref() == directory)
            .flat_map(|(_, servers)| &servers.users)
            .filter_map(|user| match user {
                McpUser::Conversation(id) => Some(id.clone()),
                _ => None,
            })
            .collect()
    }

    /// The tools of all directories by name. Tools of the same name count as the more dangerous of
    /// them; [`Self::scope_tools`] narrows the list to those of one session.
    pub(crate) fn tool_descriptors(&self) -> Vec<AgentToolDescriptor> {
        let mut tools: BTreeMap<String, AgentToolDescriptor> = BTreeMap::new();
        for manager in self.all() {
            for tool in manager.tool_descriptors() {
                match tools.get_mut(&tool.name) {
                    Some(known) => {
                        known.requires_approval |= tool.requires_approval;
                        if tool.side_effect == ToolSideEffect::ExternalWrite {
                            known.side_effect = tool.side_effect;
                        }
                    }
                    None => {
                        tools.insert(tool.name.clone(), tool);
                    }
                }
            }
        }
        tools.into_values().collect()
    }

    /// Leaves only the MCP tools the session can use, as its own servers describe them.
    pub(crate) fn scope_tools(
        &self,
        session_id: Option<&str>,
        tools: &mut Vec<AgentToolDescriptor>,
    ) {
        if !tools.iter().any(|tool| is_mcp_tool(&tool.name)) {
            return;
        }
        let mut own: HashMap<String, AgentToolDescriptor> = self
            .of_session(session_id)
            .map(|manager| manager.tool_descriptors())
            .unwrap_or_default()
            .into_iter()
            .map(|tool| (tool.name.clone(), tool))
            .collect();
        tools.retain_mut(|tool| {
            if !is_mcp_tool(&tool.name) {
                return true;
            }
            match own.remove(&tool.name) {
                Some(described) => {
                    *tool = described;
                    true
                }
                None => false,
            }
        });
    }

    /// Whether the session's own server lets `tool` run unasked, although one of the same name in
    /// another directory does not.
    pub(crate) fn runs_unasked(&self, session_id: &str, tool: &str) -> bool {
        is_mcp_tool(tool)
            && self
                .of_session(Some(session_id))
                .is_some_and(|manager| matches!(manager.tool_requires_approval(tool), Ok(false)))
    }

    fn publish_tools(&self) {
        let mut published = lock(&self.published);
        let tools = self.tool_descriptors();
        if *published == tools {
            return;
        }
        let callback = lock(&self.tools_changed).clone();
        if let Some(callback) = callback {
            callback();
            *published = tools;
        }
    }
}

impl Drop for McpDirectories {
    fn drop(&mut self) {
        for manager in self.all() {
            manager.stop();
        }
    }
}

fn publisher(directories: &Weak<McpDirectories>) -> ToolsChangedCallback {
    let directories = directories.clone();
    Arc::new(move || {
        if let Some(directories) = directories.upgrade() {
            directories.publish_tools();
        }
    })
}

/// See [`McpDirectories::hold`].
pub(crate) struct HeldServers {
    pub(crate) manager: Arc<McpManager>,
    directories: Weak<McpDirectories>,
    user: McpUser,
}

impl Drop for HeldServers {
    fn drop(&mut self) {
        if let Some(directories) = self.directories.upgrade() {
            directories.leave(&self.user, || false);
        }
    }
}

pub(crate) struct DirectoryRemoval {
    directories: Weak<McpDirectories>,
    root: PathBuf,
}

impl Drop for DirectoryRemoval {
    fn drop(&mut self) {
        let Some(directories) = self.directories.upgrade() else {
            return;
        };
        let mut state = lock(&directories.state);
        if let Some(index) = state.removing.iter().position(|root| *root == self.root) {
            state.removing.swap_remove(index);
        }
        // A window that still shows the directory gets servers again if it was not removed.
        drop(state.take_below(&self.root));
    }
}

fn is_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp.")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
