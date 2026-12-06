pub mod conversation;
pub mod settings;
pub mod shell;
pub mod tools;

use std::collections::HashSet;

use lilia_harness::{
    AgentMessage, LiliaMode, LiliaPermissionMode, LiliaTrajectoryView, ProductTask, Project,
};
use nana_ui::runtime::view::{Store, StorePath};

use crate::timeline::timeline_entries_from_harness;

pub use conversation::*;
pub use settings::*;
pub use shell::*;
pub use tools::*;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct WorkspaceSearchHitRow {
    pub id: String,
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub text: String,
    pub context_preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitStashEntryRow {
    pub index: usize,
    pub reference: String,
    pub branch: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitLogEntryRow {
    pub hash: String,
    pub short_hash: String,
    pub author_name: String,
    pub timestamp: String,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitWorktreeRow {
    pub path: String,
    pub branch: String,
    pub head: String,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub is_prunable: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkbenchTab {
    #[default]
    Conversation,
    Diff,
    Files,
    Terminal,
    Subagents,
    Browser,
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
            Self::Settings => "settings",
        }
    }

    pub const fn is_full_page(self) -> bool {
        matches!(self, Self::Settings)
    }

    pub const fn is_inspector_detail(self) -> bool {
        matches!(
            self,
            Self::Diff | Self::Files | Self::Terminal | Self::Subagents | Self::Browser
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    #[default]
    Appearance,
    Providers,
    WebSearch,
    Profiles,
    Mcp,
    Skills,
    Hooks,
    Extensions,
    Memories,
    Automations,
    Remote,
    DataImport,
    Telemetry,
}

impl SettingsSection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Providers => "providers",
            Self::WebSearch => "web_search",
            Self::Profiles => "profiles",
            Self::Mcp => "mcp",
            Self::Skills => "skills",
            Self::Hooks => "hooks",
            Self::Extensions => "extensions",
            Self::Memories => "memories",
            Self::Automations => "automations",
            Self::Remote => "remote",
            Self::DataImport => "data_import",
            Self::Telemetry => "telemetry",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Appearance => "外观",
            Self::Providers => "模型服务",
            Self::WebSearch => "联网搜索",
            Self::Profiles => "自定义配置",
            Self::Mcp => "MCP 服务",
            Self::Skills => "技能管理",
            Self::Hooks => "生命周期 Hooks",
            Self::Extensions => "本地扩展",
            Self::Memories => "长期记忆",
            Self::Automations => "定时自动化",
            Self::Remote => "远程控制",
            Self::DataImport => "旧数据导入",
            Self::Telemetry => "运行概览",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Store)]
pub struct WorkbenchStore {
    pub shell: ShellStore,
    pub conversation: ConversationStore,
    pub tools: ToolsStore,
    pub settings: SettingsStore,
}

impl WorkbenchStore {
    pub fn initial(mode: LiliaMode) -> Self {
        Self {
            shell: ShellStore::initial(),
            conversation: ConversationStore::initial(mode),
            tools: ToolsStore::initial(String::from("未检查 Git 仓库")),
            settings: SettingsStore::initial(mode),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_persisted(
        mode: LiliaMode,
        projects: &[Project],
        tasks: &[ProductTask],
        active_project_id: String,
        active_task_id: String,
        messages: &[AgentMessage],
        trajectory_view: Option<&LiliaTrajectoryView>,
        provider_ready: bool,
    ) -> Self {
        let project_rows: Vec<ProjectRow> = projects.iter().map(ProjectRow::from_project).collect();
        let task_rows: Vec<TaskRow> = tasks.iter().map(TaskRow::from_task).collect();
        let timeline_entries =
            timeline_entries_from_harness(messages, trajectory_view, &HashSet::new());
        let approval_rows = trajectory_view
            .map(approval_rows_from_view)
            .unwrap_or_default();
        let trajectory = trajectory_view
            .map(trajectory_rows_from_view)
            .unwrap_or_default();
        let terminal_records = terminal_rows_from_task(messages, trajectory_view);
        let telemetry = TelemetrySnapshot::from_view(trajectory_view);
        let pending_approval_count = trajectory_view
            .map(LiliaTrajectoryView::pending_approval_count)
            .unwrap_or(0);
        let timeline_event_count = trajectory_view.map(|view| view.total_events).unwrap_or(0);

        let mut shell = ShellStore::initial();
        shell.active_project_id = active_project_id;
        shell.active_task_id = active_task_id;
        shell.projects = project_rows;
        shell.tasks = task_rows;

        let mut conversation = ConversationStore::initial(mode);
        conversation.pending_approval_count = pending_approval_count;
        conversation.timeline_event_count = timeline_event_count;
        conversation.timeline_entries = timeline_entries;
        conversation.approvals = approval_rows;

        let mut tools = ToolsStore::initial(String::from("请选择包含工作区的项目以查看 Git 状态"));
        tools.trajectory = trajectory;
        tools.terminal_records = terminal_records;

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

pub fn permission_mode_label_zh(key: &str) -> &'static str {
    match key {
        "full" | "auto_edit" => "自动编辑",
        "bypass" => "全部自动",
        "read_only" => "只读",
        _ => "询问",
    }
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
    let conv = store.conversation();
    !conv.approvals().get().is_empty()
        || !conv.pending_plan_reviews().get().is_empty()
        || !conv.pending_ask_users().get().is_empty()
}

pub fn has_blocking_interaction_untracked(store: Store<WorkbenchStore>) -> bool {
    let conv = store.conversation();
    !conv.approvals().get_untracked().is_empty()
        || !conv.pending_plan_reviews().get_untracked().is_empty()
        || !conv.pending_ask_users().get_untracked().is_empty()
}
