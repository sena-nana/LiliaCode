use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use lilia_harness::{
    ConversationId, ConversationRunState, ConversationRunStates, FoundMessages,
    PairedDeviceSummary, ProductConversation, Project, ProjectCommandRequest, RemoteControlStatus,
    WindowWorkspace, WorkspaceRef,
};
use lilia_product::{same_label, sort_labels};
use nana_ui::runtime::view::{Store, StoreList, StorePath};
use nana_ui::runtime::{DockAxis, DockNode};
use nana_ui::settings::AppearanceSettings;
use serde::{Deserialize, Deserializer, Serialize};

use super::{
    ConversationStoreStoreFields, SettingsStoreStoreFields, TimelineStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};

pub fn dock_id_for_tab(tab: WorkbenchTab) -> Option<&'static str> {
    match tab {
        WorkbenchTab::Conversation => Some("conversation"),
        WorkbenchTab::Diff => Some("diff"),
        WorkbenchTab::Files => Some("files"),
        WorkbenchTab::Terminal => Some("terminal"),
        WorkbenchTab::Subagents => Some("subagents"),
        WorkbenchTab::Browser => Some("browser"),
        WorkbenchTab::PluginPanel => Some("plugin_panel"),
        WorkbenchTab::Tasks | WorkbenchTab::Settings => None,
    }
}

pub fn tab_for_dock_id(id: &str) -> Option<WorkbenchTab> {
    match id {
        "conversation" => Some(WorkbenchTab::Conversation),
        "diff" => Some(WorkbenchTab::Diff),
        "files" => Some(WorkbenchTab::Files),
        "terminal" => Some(WorkbenchTab::Terminal),
        "subagents" => Some(WorkbenchTab::Subagents),
        "browser" => Some(WorkbenchTab::Browser),
        "plugin_panel" => Some(WorkbenchTab::PluginPanel),
        _ => None,
    }
}

pub fn default_dock_root() -> DockNode {
    DockNode::split(
        DockAxis::Horizontal,
        0.56,
        DockNode::item("conversation", None),
        DockNode::tabs(
            [
                "diff",
                "files",
                "terminal",
                "browser",
                "subagents",
                "plugin_panel",
            ],
            "diff",
            [
                ("diff", None),
                ("files", None),
                ("terminal", None),
                ("browser", None),
                ("subagents", None),
                ("plugin_panel", None),
            ],
        ),
    )
}

pub fn activate_dock_tab(node: &mut DockNode, target: &str) -> bool {
    match node {
        DockNode::Item { .. } => false,
        DockNode::Tabs { tabs, active, .. } => {
            if let Some(found) = tabs.iter().find(|id| id.as_ref() == target) {
                *active = std::sync::Arc::clone(found);
                true
            } else {
                false
            }
        }
        DockNode::Split { first, second, .. } => {
            activate_dock_tab(first, target) || activate_dock_tab(second, target)
        }
    }
}

pub fn default_dock_hidden() -> Vec<String> {
    vec![
        String::from("terminal"),
        String::from("diff"),
        String::from("files"),
        String::from("browser"),
        String::from("subagents"),
        String::from("plugin_panel"),
    ]
}

pub fn is_dock_pane_open(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> bool {
    let Some(id) = dock_id_for_tab(tab) else {
        return false;
    };
    !store
        .shell()
        .dock_hidden()
        .get()
        .iter()
        .any(|hidden| hidden == id)
}

pub fn is_dock_pane_open_untracked(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> bool {
    let Some(id) = dock_id_for_tab(tab) else {
        return false;
    };
    !store
        .shell()
        .dock_hidden()
        .get_untracked()
        .iter()
        .any(|hidden| hidden == id)
}

/// Tab a group shows: its active one, or the first that is not hidden.
fn front_tab<'a>(node: &'a DockNode, target: &str, hidden: &[String]) -> Option<&'a str> {
    match node {
        DockNode::Item { id, .. } => (id.as_ref() == target).then_some(id.as_ref()),
        DockNode::Tabs { tabs, active, .. } => {
            if !tabs.iter().any(|id| id.as_ref() == target) {
                return None;
            }
            let shown = |id: &str| !hidden.iter().any(|hidden| hidden == id);
            if shown(active) {
                return Some(active);
            }
            tabs.iter().map(AsRef::as_ref).find(|id| shown(id))
        }
        DockNode::Split { first, second, .. } => {
            front_tab(first, target, hidden).or_else(|| front_tab(second, target, hidden))
        }
    }
}

fn is_front(root: &DockNode, hidden: &[String], tab: WorkbenchTab) -> bool {
    dock_id_for_tab(tab).is_some_and(|id| {
        !hidden.iter().any(|hidden| hidden == id) && front_tab(root, id, hidden) == Some(id)
    })
}

/// Whether the panel is on screen, rather than open behind another tab of its group.
pub fn is_dock_pane_front(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> bool {
    let shell = store.shell();
    is_front(&shell.dock_root().get(), &shell.dock_hidden().get(), tab)
}

/// Names the directory the window shows; see [`lilia_harness::WorkspaceRef::parse`].
pub fn active_workspace_id(store: Store<WorkbenchStore>) -> String {
    let shell = store.shell();
    match ConversationId::new(shell.worktree_conversation_id().get_untracked()) {
        Ok(conversation) => WorkspaceRef::Conversation(conversation).key(),
        Err(_) => shell.active_project_id().get_untracked(),
    }
}

pub fn is_dock_pane_front_untracked(store: Store<WorkbenchStore>, tab: WorkbenchTab) -> bool {
    let shell = store.shell();
    is_front(
        &shell.dock_root().get_untracked(),
        &shell.dock_hidden().get_untracked(),
        tab,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveConversationCapabilities {
    pub read_only_reason: Option<lilia_harness::ConversationReadOnlyReason>,
    pub can_send: bool,
    pub can_mutate_timeline: bool,
    pub show_archived_status: bool,
    pub show_provider_warning: bool,
    pub show_blocking_interactions: bool,
}

/// The project of the conversation that is shown.
pub fn active_conversation_project_id(store: Store<WorkbenchStore>) -> String {
    let shell = store.shell();
    let conversation = shell.active_conversation_id().get();
    let listed = shell.conversations().with(|conversations| {
        let shown = conversations.iter().find(|one| one.id == conversation);
        shown.map(|shown| shown.project_id.clone())
    });
    listed.unwrap_or_else(|| shell.active_project_id().get())
}

pub fn active_conversation_read_only_reason(
    store: Store<WorkbenchStore>,
) -> Option<lilia_harness::ConversationReadOnlyReason> {
    let shell = store.shell();
    let active_conversation = shell.active_conversation_id().get();
    if active_conversation.is_empty() {
        return None;
    }
    if shell
        .unreadable_conversation_ids()
        .with(|ids| ids.contains(&active_conversation))
    {
        return Some(lilia_harness::ConversationReadOnlyReason::HistoryUnreadable);
    }
    if shell
        .archived_conversation_ids()
        .get()
        .iter()
        .any(|id| id == &active_conversation)
    {
        return Some(lilia_harness::ConversationReadOnlyReason::ConversationArchived);
    }
    let project_id = active_conversation_project_id(store);
    if !project_id.is_empty()
        && shell
            .archived_project_ids()
            .get()
            .iter()
            .any(|id| id == &project_id)
    {
        return Some(lilia_harness::ConversationReadOnlyReason::ProjectArchived);
    }
    None
}

pub fn conversation_read_only_reason_untracked(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
) -> Option<lilia_harness::ConversationReadOnlyReason> {
    if conversation_id.is_empty() {
        return None;
    }
    let shell = store.shell();
    if shell
        .unreadable_conversation_ids()
        .get_untracked()
        .iter()
        .any(|id| id == conversation_id)
    {
        return Some(lilia_harness::ConversationReadOnlyReason::HistoryUnreadable);
    }
    if shell
        .archived_conversation_ids()
        .get_untracked()
        .iter()
        .any(|id| id == conversation_id)
    {
        return Some(lilia_harness::ConversationReadOnlyReason::ConversationArchived);
    }
    let project_id = shell
        .conversations()
        .get_untracked()
        .into_iter()
        .find(|t| t.id == conversation_id)
        .map(|t| t.project_id)
        .unwrap_or_else(|| shell.active_project_id().get_untracked());
    if !project_id.is_empty()
        && shell
            .archived_project_ids()
            .get_untracked()
            .iter()
            .any(|id| id == &project_id)
    {
        return Some(lilia_harness::ConversationReadOnlyReason::ProjectArchived);
    }
    None
}

pub fn active_conversation_capabilities(
    store: Store<WorkbenchStore>,
) -> ActiveConversationCapabilities {
    let read_only_reason = active_conversation_read_only_reason(store);
    let writable = read_only_reason.is_none();
    let shell = store.shell();
    let settings = store.settings();
    let conv = store.conversation();
    ActiveConversationCapabilities {
        read_only_reason,
        can_send: writable,
        can_mutate_timeline: writable,
        show_archived_status: matches!(
            read_only_reason,
            Some(
                lilia_harness::ConversationReadOnlyReason::ConversationArchived
                    | lilia_harness::ConversationReadOnlyReason::ProjectArchived
            )
        ),
        show_provider_warning: writable
            && shell.providers_initialized().get()
            && !settings.provider_ready().get()
            && !conv.timeline().timeline_entries().is_empty(),
        show_blocking_interactions: writable && crate::store::has_blocking_interaction(store),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct InterruptedConversationRow {
    pub conversation_id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GlobalPendingInteractionRow {
    pub conversation_id: String,
    pub conversation_title: String,
    pub kind_label: String,
    pub count: usize,
}

/// How large the text of the messages in a conversation is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageTextSize {
    Small,
    #[default]
    Standard,
    Large,
    ExtraLarge,
}

impl MessageTextSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Standard, Self::Large, Self::ExtraLarge];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Small => "小",
            Self::Standard => "标准",
            Self::Large => "大",
            Self::ExtraLarge => "特大",
        }
    }

    pub fn px(self) -> f32 {
        match self {
            Self::Small => 12.0,
            Self::Standard => 13.0,
            Self::Large => 15.0,
            Self::ExtraLarge => 17.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceLayoutPrefs {
    #[serde(default = "default_true")]
    pub sidebar_visible: bool,
    #[serde(default)]
    pub inspector_visible: bool,
    #[serde(default)]
    pub diff_split_layout: bool,
    #[serde(default)]
    pub active_project_id: String,
    #[serde(default)]
    #[serde(rename = "active_task_id")]
    pub active_conversation_id: String,
    #[serde(default)]
    pub active_right_panel: String,
    /// The panel shown as the panel of a plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_panel: Option<String>,
    #[serde(default)]
    pub inspector_width_px: Option<u32>,
    #[serde(default)]
    pub sidebar_width_px: Option<u32>,
    #[serde(default)]
    pub right_terminal_dock_height_px: Option<u32>,
    #[serde(default)]
    pub active_mode: String,
    #[serde(default = "default_conversation_sort_mode")]
    #[serde(rename = "task_sort_mode")]
    pub conversation_sort_mode: String,
    #[serde(default)]
    pub close_to_tray: bool,
    #[serde(default)]
    pub browser_allow_localhost: bool,
    #[serde(default, deserialize_with = "known_text_size")]
    pub message_text_size: MessageTextSize,
}

/// A size only a newer version knows does not cost the user the rest of the file.
fn known_text_size<'de, D: Deserializer<'de>>(stored: D) -> Result<MessageTextSize, D::Error> {
    let stored = serde_json::Value::deserialize(stored)?;
    Ok(serde_json::from_value(stored).unwrap_or_default())
}

fn default_true() -> bool {
    true
}

fn default_conversation_sort_mode() -> String {
    String::from("recent")
}

impl Default for WorkspaceLayoutPrefs {
    fn default() -> Self {
        Self {
            sidebar_visible: true,
            inspector_visible: false,
            diff_split_layout: false,
            active_project_id: String::new(),
            active_conversation_id: String::new(),
            active_right_panel: String::new(),
            inspector_width_px: None,
            sidebar_width_px: None,
            right_terminal_dock_height_px: None,
            active_mode: String::new(),
            conversation_sort_mode: default_conversation_sort_mode(),
            close_to_tray: false,
            browser_allow_localhost: false,
            plugin_panel: None,
            message_text_size: MessageTextSize::default(),
        }
    }
}

pub(crate) const DEFAULT_INSPECTOR_WIDTH_PX: u32 = 460;
pub(crate) const DEFAULT_SIDEBAR_WIDTH_PX: u32 = 240;

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub workspace_path: String,
}

impl ProjectRow {
    pub fn from_project(project: &Project) -> Self {
        Self {
            id: project.id.as_str().to_owned(),
            name: project.name.clone(),
            workspace_path: project
                .workspace_path
                .clone()
                .unwrap_or_else(|| String::from("未绑定工作区")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ConversationRow {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub run_state: ConversationRunState,
    pub updated_at_ms: i64,
    pub labels: Vec<String>,
    pub forked_from: Option<String>,
    /// Belongs to a step of a workflow run, from where it is opened.
    pub of_workflow_run: bool,
}

impl ConversationRow {
    pub fn from_conversation(
        conversation: &ProductConversation,
        run_states: &ConversationRunStates,
    ) -> Self {
        Self {
            id: conversation.id.as_str().to_owned(),
            project_id: conversation.project_id.as_str().to_owned(),
            title: conversation.title.clone(),
            run_state: run_states.state(&conversation.id),
            updated_at_ms: conversation.updated_at.max(conversation.created_at),
            labels: conversation.labels.clone(),
            forked_from: conversation
                .forked_from
                .as_ref()
                .map(|id| id.as_str().to_owned()),
            of_workflow_run: conversation.workflow_run_id.is_some(),
        }
    }
}

/// What a window is to show once it is loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionLoad {
    pub project_id: Option<String>,
    pub conversation_id: Option<String>,
    /// Stays if it is in the project.
    pub current_conversation_id: Option<String>,
}

/// The messages that contain what the sidebar searches for, by conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageHits {
    pub query: String,
    pub found: BTreeMap<String, FoundMessages>,
}

/// The labels of these conversations, each once and in alphabetical order.
pub fn labels_of<'a>(rows: impl IntoIterator<Item = &'a ConversationRow>) -> Vec<String> {
    let in_use: BTreeSet<&String> = rows.into_iter().flat_map(|row| &row.labels).collect();
    let mut labels: Vec<String> = in_use.into_iter().cloned().collect();
    sort_labels(&mut labels);
    labels.dedup_by(|one, other| same_label(one, other));
    labels
}

/// Whether the sidebar lists only what the search or the chosen labels leave.
pub fn sidebar_is_filtered(store: Store<WorkbenchStore>) -> bool {
    let shell = store.shell();
    shell
        .sidebar_search()
        .with(|query| !query.trim().is_empty())
        || shell.sidebar_tags().with(|tags| !tags.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct RemoteDeviceRow {
    pub device_id: String,
    pub device_name: String,
    pub paired_at_unix_ms: u64,
    pub last_seen_unix_ms: u64,
}

impl RemoteDeviceRow {
    pub fn from_summary(summary: &PairedDeviceSummary) -> Self {
        Self {
            device_id: summary.device_id.clone(),
            device_name: summary.device_name.clone(),
            paired_at_unix_ms: summary.paired_at_unix_ms,
            last_seen_unix_ms: summary.last_seen_unix_ms,
        }
    }
}

pub fn remote_device_rows_from_status(status: &RemoteControlStatus) -> Vec<RemoteDeviceRow> {
    status
        .paired_devices
        .iter()
        .map(RemoteDeviceRow::from_summary)
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Store)]
pub enum SidebarMenuKind {
    #[default]
    None,
    Project,
    Conversation,
}

/// Commands of a project that wait for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCommandsPrompt {
    pub workspace: WindowWorkspace,
    pub requests: Vec<ProjectCommandRequest>,
    /// Whether code hints wait for the same answer.
    pub code_hints: bool,
}

#[derive(Clone, Debug, PartialEq, Store)]
pub struct ShellStore {
    pub window: u64,
    pub project_commands: Option<ProjectCommandsPrompt>,
    pub active_tab: WorkbenchTab,
    pub theme_name: String,
    pub appearance_settings: AppearanceSettings,
    pub message_text_size: MessageTextSize,
    pub sidebar_visible: bool,
    pub sidebar_search: String,
    pub pinned_conversation_ids: Vec<String>,
    pub archived_conversation_ids: Vec<String>,
    /// Their history cannot be read.
    pub unreadable_conversation_ids: Vec<String>,
    pub conversation_sort_mode: String,
    pub close_to_tray: bool,
    pub diff_split_layout: bool,
    pub inspector_visible: bool,
    pub active_right_panel: WorkbenchTab,
    pub dock_root: DockNode,
    pub dock_hidden: Vec<String>,
    pub inspector_width_px: u32,
    pub inspector_user_resized: bool,
    pub sidebar_width_px: u32,
    pub sidebar_user_resized: bool,
    pub sidebar_search_open: bool,
    pub activity_focus_id: String,
    pub active_project_id: String,
    pub active_conversation_id: String,
    /// The number of the latest request for what the window shows.
    pub selection_request: u64,
    /// The selection whose conversation the window shows. An older one than requested while it loads.
    pub selection_shown: u64,
    /// What the user chose while it loads. A reload in the background is not listed.
    pub loading_selection: Option<SelectionLoad>,
    /// The active conversation when it works in its own worktree, otherwise empty.
    pub worktree_conversation_id: String,
    /// Every conversation that has a worktree of its own.
    pub worktree_conversation_ids: BTreeSet<String>,
    pub projects: Vec<ProjectRow>,
    pub conversations: Vec<ConversationRow>,
    pub renaming_project_id: String,
    pub renaming_conversation_id: String,
    pub rename_draft: String,
    pub toast_message: String,
    pub toast_tone: String,
    pub toast_visible: bool,
    pub confirm_open: bool,
    pub confirm_title: String,
    pub confirm_message: String,
    pub confirm_action_label: String,
    pub confirm_danger: bool,
    pub command_palette_open: bool,
    pub remote_host_enabled: bool,
    pub remote_keep_awake: bool,
    pub remote_state_label: String,
    pub remote_pc_name: String,
    pub remote_pairing_uri: String,
    pub remote_devices: Vec<RemoteDeviceRow>,
    pub providers_initialized: bool,
    pub now_unix_ms: i64,
    // --- desktop-chat Wave 2 ShellStore additions ---
    pub theme_preference: String,
    pub pinned_project_ids: Vec<String>,
    pub archived_project_ids: Vec<String>,
    pub sidebar_message_matches: Arc<MessageHits>,
    /// Only conversations that have all of them are listed.
    pub sidebar_tags: Vec<String>,
    pub interrupted_conversations: Vec<InterruptedConversationRow>,
    pub global_pending_interactions: Vec<GlobalPendingInteractionRow>,
    pub sidebar_menu_kind: SidebarMenuKind,
    pub sidebar_menu_target_id: String,
    pub sidebar_menu_subview: String,
    pub workspace_settings_open: bool,
    pub workspace_settings_project_id: String,
    pub workspace_settings_name: String,
    pub workspace_settings_path: String,
    pub workspace_settings_permission_mode: String,
    pub workspace_settings_reasoning_effort: String,
    pub workspace_settings_plan_mode: bool,
}

impl ShellStore {
    pub fn initial() -> Self {
        Self {
            active_tab: WorkbenchTab::Conversation,
            window: 0,
            project_commands: None,
            theme_name: String::from("dark"),
            appearance_settings: AppearanceSettings::default(),
            message_text_size: MessageTextSize::default(),
            sidebar_visible: true,
            sidebar_search: String::new(),
            pinned_conversation_ids: Vec::new(),
            archived_conversation_ids: Vec::new(),
            unreadable_conversation_ids: Vec::new(),
            conversation_sort_mode: default_conversation_sort_mode(),
            close_to_tray: false,
            diff_split_layout: false,
            inspector_visible: false,
            active_right_panel: WorkbenchTab::Diff,
            dock_root: default_dock_root(),
            dock_hidden: default_dock_hidden(),
            inspector_width_px: DEFAULT_INSPECTOR_WIDTH_PX,
            inspector_user_resized: false,
            sidebar_width_px: DEFAULT_SIDEBAR_WIDTH_PX,
            sidebar_user_resized: false,
            sidebar_search_open: false,
            activity_focus_id: String::new(),
            active_project_id: String::new(),
            active_conversation_id: String::new(),
            selection_request: 0,
            selection_shown: 0,
            loading_selection: None,
            worktree_conversation_id: String::new(),
            worktree_conversation_ids: BTreeSet::new(),
            projects: Vec::new(),
            conversations: Vec::new(),
            renaming_project_id: String::new(),
            renaming_conversation_id: String::new(),
            rename_draft: String::new(),
            toast_message: String::new(),
            toast_tone: String::from("info"),
            toast_visible: false,
            confirm_open: false,
            confirm_title: String::new(),
            confirm_message: String::new(),
            confirm_action_label: String::from("确认"),
            confirm_danger: true,
            command_palette_open: false,
            remote_host_enabled: false,
            remote_keep_awake: false,
            remote_state_label: String::from("disabled"),
            remote_pc_name: String::from("Lilia PC"),
            remote_pairing_uri: String::new(),
            remote_devices: Vec::new(),
            providers_initialized: false,
            now_unix_ms: current_unix_ms(),
            theme_preference: String::from("dark"),
            pinned_project_ids: Vec::new(),
            archived_project_ids: Vec::new(),
            sidebar_message_matches: Arc::default(),
            sidebar_tags: Vec::new(),
            interrupted_conversations: Vec::new(),
            global_pending_interactions: Vec::new(),
            sidebar_menu_kind: SidebarMenuKind::None,
            sidebar_menu_target_id: String::new(),
            sidebar_menu_subview: String::new(),
            workspace_settings_open: false,
            workspace_settings_project_id: String::new(),
            workspace_settings_name: String::new(),
            workspace_settings_path: String::new(),
            workspace_settings_permission_mode: String::new(),
            workspace_settings_reasoning_effort: String::new(),
            workspace_settings_plan_mode: false,
        }
    }
}

pub fn current_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
