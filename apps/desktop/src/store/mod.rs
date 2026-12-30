pub mod assets;
pub mod attention;
mod automation_merge;
pub mod automation_runs;
pub mod automation_steps;
pub mod automations;
pub mod conversation;
pub mod diagrams;
pub mod memories;
pub mod milestones;
pub mod outputs;
pub mod overlay;
pub mod plugins;
pub mod project_overview;
pub mod project_page;
pub mod schedule;
pub mod settings;
pub mod shell;
pub mod tools;
mod versions;

use std::collections::HashSet;

use lilia_harness::{
    AgentMessage, ConversationRunStates, LiliaMode, LiliaPermissionMode, LiliaTrajectoryView,
    ProductConversation, Project,
};
use nana_ui::runtime::view::{Store, StorePath};

use crate::timeline::timeline_entries_from_harness;

pub use assets::*;
pub use attention::*;
pub use automation_merge::{DraftField, FirstChange, merge_changes};
pub use automation_runs::*;
pub use automation_steps::*;
pub use automations::*;
pub use conversation::*;
pub use diagrams::*;
pub use memories::*;
pub use milestones::*;
pub use outputs::*;
pub use overlay::*;
pub use plugins::*;
pub use project_overview::*;
pub use project_page::*;
pub use schedule::*;
pub use settings::*;
pub use shell::*;
pub use tools::*;
pub use versions::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkbenchTab {
    #[default]
    Conversation,
    Diff,
    Files,
    Terminal,
    Subagents,
    Browser,
    /// What a plugin shows beside the conversation. Which panel it is, is kept apart.
    PluginPanel,
    /// The tasks of a project. Opened from the sidebar, not by an action of its own.
    Tasks,
    Settings,
}

impl WorkbenchTab {
    pub const ALL: [Self; 7] = [
        Self::Conversation,
        Self::Diff,
        Self::Files,
        Self::Terminal,
        Self::Subagents,
        Self::Browser,
        Self::Settings,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Conversation => "Conversation",
            Self::Diff => "Diff",
            Self::Files => "Files",
            Self::Terminal => "Terminal",
            Self::Subagents => "Subagents",
            Self::Browser => "Browser",
            Self::PluginPanel => "PluginPanel",
            Self::Tasks => "Tasks",
            Self::Settings => "Settings",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Diff => "diff",
            Self::Files => "files",
            Self::Terminal => "terminal",
            Self::Subagents => "subagents",
            Self::Browser => "browser",
            Self::PluginPanel => "plugin_panel",
            Self::Tasks => "tasks",
            Self::Settings => "settings",
        }
    }

    pub const fn is_full_page(self) -> bool {
        matches!(self, Self::Tasks | Self::Settings)
    }

    pub const fn is_inspector_detail(self) -> bool {
        matches!(
            self,
            Self::Diff
                | Self::Files
                | Self::Terminal
                | Self::Subagents
                | Self::Browser
                | Self::PluginPanel
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    #[default]
    Appearance,
    Providers,
    Permissions,
    Capabilities,
    Memory,
    Remote,
    Advanced,
}

impl SettingsSection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Providers => "providers",
            Self::Permissions => "permissions",
            Self::Capabilities => "capabilities",
            Self::Memory => "memory",
            Self::Remote => "remote",
            Self::Advanced => "advanced",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Appearance => "外观与通用",
            Self::Providers => "模型服务",
            Self::Permissions => "权限与安全",
            Self::Capabilities => "能力与扩展",
            Self::Memory => "记忆",
            Self::Remote => "远程控制",
            Self::Advanced => "高级与开发者",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Store)]
pub struct WorkbenchStore {
    pub shell: ShellStore,
    pub conversation: ConversationStore,
    pub tools: ToolsStore,
    pub settings: SettingsStore,
    pub project_page: ProjectPageStore,
    pub outputs: OutputsStore,
    pub memories: MemoriesStore,
    pub plugins: PluginsStore,
}

impl WorkbenchStore {
    pub fn initial(mode: LiliaMode) -> Self {
        Self {
            shell: ShellStore::initial(),
            conversation: ConversationStore::initial(mode),
            tools: ToolsStore::initial(String::from("未检查 Git 仓库")),
            settings: SettingsStore::initial(mode),
            project_page: ProjectPageStore::default(),
            outputs: OutputsStore::initial(),
            memories: MemoriesStore::default(),
            plugins: PluginsStore::default(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_persisted(
        mode: LiliaMode,
        projects: &[Project],
        conversations: &[ProductConversation],
        run_states: &ConversationRunStates,
        active_project_id: String,
        active_conversation_id: String,
        messages: &[AgentMessage],
        trajectory_view: Option<&LiliaTrajectoryView>,
        provider_ready: bool,
    ) -> Self {
        let project_rows: Vec<ProjectRow> = projects.iter().map(ProjectRow::from_project).collect();
        let conversation_rows: Vec<ConversationRow> = conversations
            .iter()
            .map(|conversation| ConversationRow::from_conversation(conversation, run_states))
            .collect();
        let timeline_entries =
            timeline_entries_from_harness(messages, trajectory_view, &HashSet::new());
        let approval_rows = trajectory_view
            .map(approval_rows_from_view)
            .unwrap_or_default();
        let trajectory = trajectory_view
            .map(trajectory_rows_from_view)
            .unwrap_or_default();
        let terminal_records = terminal_rows_from_conversation(messages, trajectory_view);
        let telemetry = TelemetrySnapshot::from_view(trajectory_view);
        let pending_approval_count = trajectory_view
            .map(LiliaTrajectoryView::pending_approval_count)
            .unwrap_or(0);
        let timeline_event_count = trajectory_view.map(|view| view.total_events).unwrap_or(0);

        let mut shell = ShellStore::initial();
        shell.active_project_id = active_project_id;
        shell.active_conversation_id = active_conversation_id;
        shell.projects = project_rows;
        shell.conversations = conversation_rows;

        let mut conversation = ConversationStore::initial(mode);
        conversation.interactions.pending_approval_count = pending_approval_count;
        conversation.timeline.timeline_event_count = timeline_event_count;
        conversation.timeline.timeline_entries = timeline_entries;
        conversation.interactions.approvals = approval_rows;

        let mut tools = ToolsStore::initial(String::from("请选择包含工作区的项目以查看 Git 状态"));
        tools.subagents.trajectory = trajectory;
        tools.terminal.terminal_records = terminal_records;

        let mut settings = SettingsStore::initial(mode);
        settings.provider_ready = provider_ready;
        settings.total_tokens = telemetry.total_tokens;
        settings.cache_read_tokens = telemetry.cache_read_tokens;
        settings.cache_creation_tokens = telemetry.cache_creation_tokens;
        settings.cache_hit_label = telemetry.cache_hit_label;

        Self {
            shell,
            conversation,
            tools,
            settings,
            project_page: ProjectPageStore::default(),
            outputs: OutputsStore::initial(),
            memories: MemoriesStore::default(),
            plugins: PluginsStore::default(),
        }
    }
}

pub fn mode_label_zh(mode_id: &str) -> &'static str {
    match mode_id {
        "standard" => "标准",
        "code" => "代码",
        "minimal" => "精简",
        "creator" => "创造者",
        _ => "标准",
    }
}

pub fn permission_mode_key(mode: lilia_harness::AgentPermissionMode) -> &'static str {
    match mode {
        lilia_harness::AgentPermissionMode::Ask => "ask",
        lilia_harness::AgentPermissionMode::Full => "full",
        lilia_harness::AgentPermissionMode::ReadOnly => "read_only",
    }
}

pub fn parse_permission_mode(key: &str) -> lilia_harness::AgentPermissionMode {
    match key.trim().to_ascii_lowercase().as_str() {
        "full" | "auto" | "auto_edit" | "bypass" | "bypass_permissions" => {
            lilia_harness::AgentPermissionMode::Full
        }
        "read_only" | "readonly" => lilia_harness::AgentPermissionMode::ReadOnly,
        _ => lilia_harness::AgentPermissionMode::Ask,
    }
}

pub fn lilia_permission_mode_key(mode: LiliaPermissionMode) -> &'static str {
    match mode {
        LiliaPermissionMode::Ask => "ask",
        LiliaPermissionMode::AutoEdit => "full",
        LiliaPermissionMode::Bypass => "bypass",
        LiliaPermissionMode::ReadOnly => "read_only",
    }
}

pub fn parse_lilia_permission_mode(key: &str) -> LiliaPermissionMode {
    match key.trim().to_ascii_lowercase().as_str() {
        "full" | "auto" | "auto_edit" | "autoedit" => LiliaPermissionMode::AutoEdit,
        "bypass" | "bypass_permissions" | "bypasspermissions" => LiliaPermissionMode::Bypass,
        "read_only" | "readonly" => LiliaPermissionMode::ReadOnly,
        _ => LiliaPermissionMode::Ask,
    }
}

pub const fn permission_label(mode: LiliaPermissionMode) -> &'static str {
    match mode {
        LiliaPermissionMode::Ask => "默认询问",
        LiliaPermissionMode::AutoEdit => "自动编辑",
        LiliaPermissionMode::Bypass => "跳过权限确认",
        LiliaPermissionMode::ReadOnly => "只读",
    }
}

pub fn permission_mode_label_zh(key: &str) -> &'static str {
    permission_label(parse_lilia_permission_mode(key))
}

pub const fn normalize_right_panel(tab: WorkbenchTab) -> WorkbenchTab {
    if tab.is_inspector_detail() {
        tab
    } else {
        WorkbenchTab::Diff
    }
}

pub fn effective_right_panel(store: Store<WorkbenchStore>) -> WorkbenchTab {
    normalize_right_panel(store.shell().active_right_panel().get())
}

pub fn has_blocking_interaction(store: Store<WorkbenchStore>) -> bool {
    let interactions = store.conversation().interactions();
    !interactions.approvals().get().is_empty()
        || !interactions.pending_plan_reviews().get().is_empty()
        || !interactions.pending_ask_users().get().is_empty()
        || {
            let active = store.shell().active_conversation_id().get();
            let forms = store.settings().mcp_elicitations().get();
            forms.iter().any(|row| row.concerns(&active, &active))
                || store
                    .conversation()
                    .session()
                    .subagent_approvals()
                    .get()
                    .iter()
                    .any(|row| row.conversation_id == active)
        }
}

pub fn has_blocking_interaction_untracked(store: Store<WorkbenchStore>) -> bool {
    let interactions = store.conversation().interactions();
    !interactions.approvals().get_untracked().is_empty()
        || !interactions
            .pending_plan_reviews()
            .get_untracked()
            .is_empty()
        || !interactions.pending_ask_users().get_untracked().is_empty()
        || {
            let active = store.shell().active_conversation_id().get_untracked();
            let forms = store.settings().mcp_elicitations().get_untracked();
            forms.iter().any(|row| row.concerns(&active, &active))
                || store
                    .conversation()
                    .session()
                    .subagent_approvals()
                    .get_untracked()
                    .iter()
                    .any(|row| row.conversation_id == active)
        }
}
