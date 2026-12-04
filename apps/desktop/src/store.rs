use std::collections::{BTreeMap, HashSet};

use lilia_harness::{
    AgentMessage, AgentRole, BrowserControl, BrowserHostRequest, BrowserHostRequestKind,
    BrowserState, DetectedEnvProvider, DiffLine, DomainSummary, GitDiffResult, GitStatusSnapshot,
    LiliaMode, LiliaProviderProfile, LiliaTrajectoryView, PairedDeviceSummary, PermissionRequest,
    ProductTask, ProductTaskStatus, Project, RemoteControlStatus, RuntimeIntrospection,
    RuntimeScopeSummary, SubagentNode, UserPluginSummary, has_provider_credential,
    is_local_keyless_endpoint, redact_url,
};
use nana_ui::runtime::view::{Store, StorePath};

use crate::timeline::{TimelineEntryRow, timeline_entries_from_harness};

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

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct CustomProfileRow {
    pub name: String,
    pub base_mode: String,
    pub model_id: String,
    pub instruction_preview: String,
    pub is_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct WorkspaceFileEntryRow {
    pub path: String,
    pub name: String,
    pub parent_path: String,
    pub is_dir: bool,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ComposerAttachmentRow {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub stored_path: String,
    pub size_bytes: u64,
    pub is_image: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ComposerSkillRow {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserOptionRow {
    pub label: String,
    pub description: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserQuestionRow {
    pub id: String,
    pub question: String,
    pub options: Vec<AskUserOptionRow>,
    pub multi_select: bool,
    pub allow_free_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AskUserCardRow {
    pub session_id: String,
    pub turn_id: String,
    pub version: u64,
    pub interaction_id: String,
    pub prompt: String,
    pub questions: Vec<AskUserQuestionRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PlanStepRow {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PlanReviewCardRow {
    pub session_id: String,
    pub turn_id: String,
    pub version: u64,
    pub interaction_id: String,
    pub title: String,
    pub summary: String,
    pub plan_markdown: String,
    pub steps: Vec<PlanStepRow>,
    pub risks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct McpServerRow {
    pub name: String,
    pub transport: String,
    pub command: String,
    pub args_text: String,
    pub url: String,
    pub target_summary: String,
    pub enabled: bool,
    pub requires_approval: bool,
    pub scope: String,
    pub has_auth_token: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct HookRuleRow {
    pub id: String,
    pub event: String,
    pub matcher: String,
    pub command: String,
    pub args_text: String,
    pub enabled: bool,
    pub scope: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebSearchSettingsState {
    pub provider: String,
    pub endpoint_override: String,
    pub max_results: usize,
    pub has_api_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PtyTabRow {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub shell: String,
    pub alive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct MemoryItemRow {
    pub id: String,
    pub scope: String,
    pub title: String,
    pub content: String,
    pub tags_text: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AutomationItemRow {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub interval_secs: u64,
    pub enabled: bool,
    pub last_run_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct AutomationRunRow {
    pub run_id: String,
    pub automation_id: String,
    pub status: String,
    pub summary: String,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct MigrationRunRow {
    pub run_id: String,
    pub source_path: String,
    pub status: String,
    pub summary: String,
    pub error: String,
}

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
pub struct TaskRow {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub status: String,
}

impl TaskRow {
    pub fn from_task(task: &ProductTask) -> Self {
        Self {
            id: task.id.as_str().to_owned(),
            project_id: task
                .project_id
                .as_ref()
                .map(|id| id.as_str().to_owned())
                .unwrap_or_default(),
            title: task.title.clone(),
            status: task_status_label(task.status).to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct MessageRow {
    pub id: String,
    pub role_label: String,
    pub content: String,
    pub tool_summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ApprovalRow {
    pub session_id: String,
    pub turn_id: String,
    pub action_id: String,
    pub tool: String,
    pub summary: String,
    pub version: u64,
}

impl ApprovalRow {
    pub fn from_request(request: &PermissionRequest) -> Self {
        Self {
            session_id: request.session_id.clone(),
            turn_id: request.turn_id.clone(),
            action_id: request.action_id.clone(),
            tool: request.tool.clone(),
            summary: request.summary.clone(),
            version: request.version,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TrajectoryRow {
    pub sequence: u64,
    pub source_kind: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct LspDiagnosticRow {
    pub path: String,
    pub line: u32,
    pub character: u32,
    pub severity: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct GitStatusEntryRow {
    pub id: String,
    pub bucket: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffLineRow {
    pub id: String,
    pub kind: String,
    pub prefix: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffHunkRow {
    pub id: String,
    pub header: String,
    pub lines: Vec<DiffLineRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DiffFileRow {
    pub path: String,
    pub is_binary: bool,
    pub hunk_count: usize,
    pub hunks: Vec<DiffHunkRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct TerminalRecordRow {
    pub id: String,
    pub call_summary: String,
    pub exit_label: String,
    pub is_error: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentRow {
    pub subagent_id: String,
    pub parent_event_id: String,
    pub status: String,
    pub summary: String,
    pub event_count: usize,
}

impl SubagentRow {
    pub fn from_node(node: &SubagentNode) -> Self {
        Self {
            subagent_id: node.subagent_id.clone(),
            parent_event_id: node.parent_event_id.clone().unwrap_or_default(),
            status: node.status_label().to_owned(),
            summary: node.summary.clone(),
            event_count: node.event_count,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SubagentTranscriptRow {
    pub id: String,
    pub role: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DomainItemRow {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ProviderProfileRow {
    pub id: String,
    pub label: String,
    pub protocol_family: String,
    pub endpoint: String,
    pub model: String,
    pub credential_key: String,
    pub is_default: bool,
    pub has_credential: bool,
    pub is_local_keyless: bool,
}

impl ProviderProfileRow {
    pub fn from_profile(profile: &LiliaProviderProfile) -> Self {
        let is_anthropic = profile
            .protocol_family
            .to_ascii_lowercase()
            .starts_with("anthropic");
        Self {
            id: profile.id.clone(),
            label: profile.label.clone(),
            protocol_family: profile.protocol_family.clone(),
            endpoint: profile.endpoint.clone(),
            model: profile.model.clone(),
            credential_key: profile.credential_key.clone(),
            is_default: profile.is_default,
            has_credential: has_provider_credential(&profile.credential_key),
            is_local_keyless: !is_anthropic && is_local_keyless_endpoint(&profile.endpoint),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct DetectedEnvProviderRow {
    pub env_var: String,
    pub provider_id: String,
    pub label: String,
    pub protocol_family: String,
    pub endpoint: String,
    pub default_model: String,
    pub masked_preview: String,
}

impl DetectedEnvProviderRow {
    pub fn from_detected(detected: &DetectedEnvProvider) -> Self {
        Self {
            env_var: detected.env_var.clone(),
            provider_id: detected.provider_id.clone(),
            label: detected.label.clone(),
            protocol_family: detected.protocol_family.clone(),
            endpoint: detected.endpoint.clone(),
            default_model: detected.default_model.clone(),
            masked_preview: detected.masked_preview.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct RuntimeScopeRow {
    pub scope_id: String,
    pub plugin_id: String,
    pub generation: u64,
    pub state: String,
}

impl RuntimeScopeRow {
    pub fn from_summary(summary: &RuntimeScopeSummary) -> Self {
        Self {
            scope_id: summary.scope_id.clone(),
            plugin_id: summary.plugin_id.clone(),
            generation: summary.generation,
            state: summary.state.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct RuntimeToolRow {
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ContextProviderRow {
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct UserPluginRow {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub path: String,
    pub valid: bool,
    pub errors_summary: String,
}

impl UserPluginRow {
    pub fn from_summary(summary: &UserPluginSummary) -> Self {
        Self {
            plugin_id: summary.plugin_id.clone(),
            name: summary.name.clone(),
            version: summary.version.clone(),
            path: summary.path.clone(),
            valid: summary.valid,
            errors_summary: summary.errors.join("\n"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserTargetRow {
    pub id: String,
    pub role: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserTabRow {
    pub key: String,
    pub project_id: String,
    pub task_id: String,
    pub tab_id: String,
    pub control_label: String,
    pub is_human_control: bool,
    pub title: String,
    pub safe_url: String,
    pub lifecycle: u64,
    pub page_version: u64,
    pub target_count: usize,
    pub targets: Vec<BrowserTargetRow>,
    pub screenshot_artifact: String,
}

impl BrowserTabRow {
    pub fn from_state(state: &BrowserState) -> Self {
        let project_id = state.scope.project_id.as_str().to_owned();
        let task_id = state.scope.task_id.as_str().to_owned();
        let tab_id = state.scope.tab_id.clone();
        let (control_label, is_human_control) = match state.control {
            BrowserControl::Agent => (String::from("代理控制"), false),
            BrowserControl::Human => (String::from("人工接管"), true),
        };
        let title = if state.page.title.trim().is_empty() {
            tab_id.clone()
        } else {
            state.page.title.clone()
        };
        let safe_url = redact_url(&state.page.url);
        let targets: Vec<BrowserTargetRow> = state
            .page
            .targets
            .iter()
            .take(16)
            .map(|target| {
                let label = if target.name.trim().is_empty() {
                    target.id.clone()
                } else {
                    target.name.clone()
                };
                BrowserTargetRow {
                    id: target.id.clone(),
                    role: target.role.clone(),
                    label,
                }
            })
            .collect();
        Self {
            key: format!("{project_id}:{task_id}:{tab_id}"),
            project_id,
            task_id,
            tab_id,
            control_label,
            is_human_control,
            title,
            safe_url,
            lifecycle: state.lifecycle,
            page_version: state.page_version,
            target_count: state.page.targets.len(),
            targets,
            screenshot_artifact: state.page.screenshot_artifact.clone().unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserHostRequestRow {
    pub id: u64,
    pub scope_label: String,
    pub kind_label: String,
    pub detail: String,
    pub lifecycle: u64,
    pub page_version: u64,
}

impl BrowserHostRequestRow {
    pub fn from_request(request: &BrowserHostRequest) -> Self {
        let scope_label = format!(
            "{}:{}:{}",
            request.scope.project_id.as_str(),
            request.scope.task_id.as_str(),
            request.scope.tab_id
        );
        let (kind_label, detail) = match &request.kind {
            BrowserHostRequestKind::Download { suggested_filename } => (
                String::from("下载"),
                format!("文件: {suggested_filename}"),
            ),
            BrowserHostRequestKind::Upload { multiple } => (
                String::from("上传"),
                if *multiple {
                    String::from("请求选择多个文件")
                } else {
                    String::from("请求选择单个文件")
                },
            ),
            BrowserHostRequestKind::NewWindow { url } => (
                String::from("新窗口"),
                format!("目标地址: {}", redact_url(url)),
            ),
        };
        Self {
            id: request.id,
            scope_label,
            kind_label,
            detail,
            lifecycle: request.lifecycle,
            page_version: request.page_version,
        }
    }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetrySnapshot {
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_hit_label: String,
}

impl TelemetrySnapshot {
    pub fn from_view(view: Option<&LiliaTrajectoryView>) -> Self {
        let Some(view) = view else {
            return Self {
                total_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_hit_label: String::from("--"),
            };
        };
        let total_tokens = view.total_tokens();
        let cache_read_tokens = view.cache_read_tokens();
        let cache_creation_tokens = view.cache_creation_tokens();
        let cache_hit_label = format_cache_hit_ratio(view.cache_hit_ratio(), total_tokens);
        Self {
            total_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            cache_hit_label,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct WorkbenchStore {
    pub active_mode: String,
    pub active_tab: WorkbenchTab,
    pub theme_name: String,
    pub sidebar_visible: bool,
    pub sidebar_search: String,
    pub collapsed_project_ids: Vec<String>,
    pub active_settings_section: SettingsSection,
    pub diff_split_layout: bool,
    pub inspector_visible: bool,
    pub active_right_panel: WorkbenchTab,
    pub inspector_width_px: u32,
    pub inspector_user_resized: bool,
    pub activity_focus_id: String,
    pub active_project_id: String,
    pub active_task_id: String,
    pub pending_approval_count: usize,
    pub timeline_event_count: usize,
    pub status_text: String,
    pub toast_message: String,
    pub toast_tone: String,
    pub toast_visible: bool,
    pub toast_revision: u64,
    pub confirm_open: bool,
    pub confirm_title: String,
    pub confirm_message: String,
    pub confirm_action_label: String,
    pub confirm_danger: bool,
    pub command_palette_open: bool,
    pub draft_prompt: String,
    pub composer_attachments: Vec<ComposerAttachmentRow>,
    pub file_drag_hovering: bool,
    pub composer_popup_dismissed: bool,
    pub composer_popup_selected: usize,
    pub discovered_skills: Vec<ComposerSkillRow>,
    pub plan_mode_enabled: bool,
    pub pending_ask_users: Vec<AskUserCardRow>,
    pub ask_user_selected: Vec<String>,
    pub ask_user_free_texts: BTreeMap<String, String>,
    pub pending_plan_reviews: Vec<PlanReviewCardRow>,
    pub plan_revision_feedback: String,
    pub provider_ready: bool,
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_hit_label: String,
    pub projects: Vec<ProjectRow>,
    pub tasks: Vec<TaskRow>,
    pub workspace_files: Vec<WorkspaceFileEntryRow>,
    pub selected_file_path: String,
    pub selected_file_content: String,
    pub selected_file_truncated: bool,
    pub messages: Vec<MessageRow>,
    pub timeline_entries: Vec<TimelineEntryRow>,
    pub approvals: Vec<ApprovalRow>,
    pub trajectory: Vec<TrajectoryRow>,
    pub git_is_repo: bool,
    pub git_branch: String,
    pub git_status_summary: String,
    pub git_diff_truncated: bool,
    pub git_entries: Vec<GitStatusEntryRow>,
    pub diff_files: Vec<DiffFileRow>,
    pub terminal_records: Vec<TerminalRecordRow>,
    pub subagents: Vec<SubagentRow>,
    pub domain_memory_count: usize,
    pub domain_milestone_count: usize,
    pub domain_workflow_count: usize,
    pub domain_asset_count: usize,
    pub domain_items: Vec<DomainItemRow>,
    pub providers: Vec<ProviderProfileRow>,
    pub detected_env_providers: Vec<DetectedEnvProviderRow>,
    pub draft_provider_id: String,
    pub draft_protocol_family: String,
    pub draft_endpoint: String,
    pub draft_model: String,
    pub draft_credential_key: String,
    pub draft_api_key: String,
    pub editing_provider_id: String,
    pub provider_test_status: String,
    pub provider_testing: bool,
    pub draft_provider_is_default: bool,
    pub is_generating: bool,
    pub generating_task_id: String,
    pub streaming_reply_text: String,
    pub streaming_reasoning_text: String,
    pub streaming_status_label: String,
    pub renaming_project_id: String,
    pub renaming_task_id: String,
    pub rename_draft: String,
    pub editing_user_turn_index: Option<usize>,
    pub runtime_active_mode: String,
    pub runtime_scopes: Vec<RuntimeScopeRow>,
    pub runtime_tools: Vec<RuntimeToolRow>,
    pub runtime_context_providers: Vec<ContextProviderRow>,
    pub user_plugins: Vec<UserPluginRow>,
    pub draft_plugin_id: String,
    pub draft_plugin_name: String,
    pub draft_plugin_description: String,
    pub draft_plugin_kind: String,
    pub browser_available: bool,
    pub browser_backend_label: String,
    pub browser_tabs: Vec<BrowserTabRow>,
    pub browser_host_requests: Vec<BrowserHostRequestRow>,
    pub remote_host_enabled: bool,
    pub remote_state_label: String,
    pub remote_pc_name: String,
    pub remote_pairing_uri: String,
    pub remote_devices: Vec<RemoteDeviceRow>,
    pub mcp_servers: Vec<McpServerRow>,
    pub draft_mcp_name: String,
    pub draft_mcp_transport: String,
    pub draft_mcp_command: String,
    pub draft_mcp_args: String,
    pub draft_mcp_url: String,
    pub draft_mcp_auth_token: String,
    pub draft_mcp_requires_approval: bool,
    pub hook_rules: Vec<HookRuleRow>,
    pub draft_hook_id: String,
    pub draft_hook_event: String,
    pub draft_hook_matcher: String,
    pub draft_hook_command: String,
    pub draft_hook_args: String,
    pub draft_skill_name: String,
    pub draft_skill_description: String,
    pub draft_skill_body: String,
    pub web_search_provider: String,
    pub web_search_endpoint: String,
    pub web_search_max_results: String,
    pub web_search_api_key: String,
    pub web_search_has_key: bool,
    // M9 Files editor state
    pub selected_file_dirty: bool,
    pub selected_file_readonly: bool,
    pub selected_file_language: String,
    pub new_file_form_open: bool,
    pub draft_new_file_path: String,
    pub lsp_diagnostics: Vec<LspDiagnosticRow>,
    // M9 Diff review & commit state
    pub diff_view_staged: bool,
    pub staged_diff_truncated: bool,
    pub staged_diff_files: Vec<DiffFileRow>,
    pub draft_commit_message: String,
    // M9 Dual-Track Terminal state
    pub terminal_subtab: String,
    pub subagents_subtab: String,
    pub pty_tabs: Vec<PtyTabRow>,
    pub active_pty_id: String,
    pub pty_output_text: String,
    pub pty_cols: u16,
    pub pty_rows: u16,
    pub draft_pty_command: String,
    pub agent_terminal_running: bool,
    pub live_terminal_call_id: String,
    pub live_terminal_stdout: String,
    pub live_terminal_stderr: String,
    pub live_terminal_elapsed_ms: u64,
    pub expanded_subagent_id: String,
    pub active_subagent_transcript: Vec<SubagentTranscriptRow>,
    // M9 Browser interactive controls
    pub browser_address_input: String,
    pub active_browser_tab_key: String,
    pub browser_page_excerpt: String,
    pub browser_viewport_screenshot: String,
    pub browser_viewport_data_uri: String,
    pub browser_viewport_paint_key: u64,
    pub browser_click_target: String,
    pub browser_type_target: String,
    pub browser_type_text: String,
    // M10 Memories, Automations, Legacy Import, Custom Profiles & System Tray
    pub custom_profiles: Vec<CustomProfileRow>,
    pub active_profile_name: String,
    pub draft_profile_name: String,
    pub draft_profile_base_mode: String,
    pub draft_profile_model_id: String,
    pub draft_profile_instructions: String,
    pub memories: Vec<MemoryItemRow>,
    pub draft_editing_memory_id: String,
    pub draft_memory_scope: String,
    pub draft_memory_title: String,
    pub draft_memory_content: String,
    pub draft_memory_tags: String,
    pub automations: Vec<AutomationItemRow>,
    pub automation_runs: Vec<AutomationRunRow>,
    pub draft_editing_automation_id: String,
    pub draft_automation_name: String,
    pub draft_automation_prompt: String,
    pub draft_automation_interval_secs: String,
    pub draft_legacy_db_path: String,
    pub legacy_preview_ready: bool,
    pub legacy_preview_summary: String,
    pub legacy_preview_warnings: String,
    pub migration_runs: Vec<MigrationRunRow>,
    pub tray_active: bool,
    pub tray_keep_awake: bool,
}

impl WorkbenchStore {
    pub fn initial(mode: LiliaMode) -> Self {
        Self {
            active_mode: mode.as_str().to_owned(),
            active_tab: WorkbenchTab::Conversation,
            theme_name: String::from("dark"),
            sidebar_visible: true,
            sidebar_search: String::new(),
            collapsed_project_ids: Vec::new(),
            active_settings_section: SettingsSection::Appearance,
            diff_split_layout: false,
            inspector_visible: false,
            active_right_panel: WorkbenchTab::Diff,
            inspector_width_px: 460,
            inspector_user_resized: false,
            activity_focus_id: String::new(),
            active_project_id: String::new(),
            active_task_id: String::new(),
            pending_approval_count: 0,
            timeline_event_count: 0,
            status_text: format!("工作台就绪 · {}模式", mode_label_zh(mode.as_str())),
            toast_message: String::new(),
            toast_tone: String::from("info"),
            toast_visible: false,
            toast_revision: 0,
            confirm_open: false,
            confirm_title: String::new(),
            confirm_message: String::new(),
            confirm_action_label: String::from("确认"),
            confirm_danger: true,
            command_palette_open: false,
            draft_prompt: String::new(),
            composer_attachments: Vec::new(),
            file_drag_hovering: false,
            composer_popup_dismissed: false,
            composer_popup_selected: 0,
            discovered_skills: Vec::new(),
            plan_mode_enabled: false,
            pending_ask_users: Vec::new(),
            ask_user_selected: Vec::new(),
            ask_user_free_texts: BTreeMap::new(),
            pending_plan_reviews: Vec::new(),
            plan_revision_feedback: String::new(),
            provider_ready: false,
            total_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_hit_label: String::from("--"),
            projects: Vec::new(),
            tasks: Vec::new(),
            workspace_files: Vec::new(),
            selected_file_path: String::new(),
            selected_file_content: String::new(),
            selected_file_truncated: false,
            messages: Vec::new(),
            timeline_entries: Vec::new(),
            approvals: Vec::new(),
            trajectory: Vec::new(),
            git_is_repo: false,
            git_branch: String::new(),
            git_status_summary: String::from("未检查 Git 仓库"),
            git_diff_truncated: false,
            git_entries: Vec::new(),
            diff_files: Vec::new(),
            terminal_records: Vec::new(),
            subagents: Vec::new(),
            domain_memory_count: 0,
            domain_milestone_count: 0,
            domain_workflow_count: 0,
            domain_asset_count: 0,
            domain_items: Vec::new(),
            providers: Vec::new(),
            detected_env_providers: Vec::new(),
            draft_provider_id: String::new(),
            draft_protocol_family: String::new(),
            draft_endpoint: String::new(),
            draft_model: String::new(),
            draft_credential_key: String::new(),
            draft_api_key: String::new(),
            editing_provider_id: String::new(),
            provider_test_status: String::new(),
            provider_testing: false,
            draft_provider_is_default: true,
            is_generating: false,
            generating_task_id: String::new(),
            streaming_reply_text: String::new(),
            streaming_reasoning_text: String::new(),
            streaming_status_label: String::new(),
            renaming_project_id: String::new(),
            renaming_task_id: String::new(),
            rename_draft: String::new(),
            editing_user_turn_index: None,
            runtime_active_mode: mode.as_str().to_owned(),
            runtime_scopes: Vec::new(),
            runtime_tools: Vec::new(),
            runtime_context_providers: Vec::new(),
            user_plugins: Vec::new(),
            draft_plugin_id: String::new(),
            draft_plugin_name: String::new(),
            draft_plugin_description: String::new(),
            draft_plugin_kind: String::from("rust_crate"),
            browser_available: false,
            browser_backend_label: format_browser_backend_label(false, "unavailable"),
            browser_tabs: Vec::new(),
            browser_host_requests: Vec::new(),
            remote_host_enabled: false,
            remote_state_label: String::from("disabled"),
            remote_pc_name: String::from("Lilia PC"),
            remote_pairing_uri: String::new(),
            remote_devices: Vec::new(),
            mcp_servers: Vec::new(),
            draft_mcp_name: String::new(),
            draft_mcp_transport: String::from("stdio"),
            draft_mcp_command: String::new(),
            draft_mcp_args: String::new(),
            draft_mcp_url: String::new(),
            draft_mcp_auth_token: String::new(),
            draft_mcp_requires_approval: true,
            hook_rules: Vec::new(),
            draft_hook_id: String::new(),
            draft_hook_event: String::from("PreToolUse"),
            draft_hook_matcher: String::from("*"),
            draft_hook_command: String::new(),
            draft_hook_args: String::new(),
            draft_skill_name: String::new(),
            draft_skill_description: String::new(),
            draft_skill_body: String::new(),
            web_search_provider: String::from("auto"),
            web_search_endpoint: String::new(),
            web_search_max_results: String::from("5"),
            web_search_api_key: String::new(),
            web_search_has_key: false,
            selected_file_dirty: false,
            selected_file_readonly: false,
            selected_file_language: String::new(),
            new_file_form_open: false,
            draft_new_file_path: String::new(),
            lsp_diagnostics: Vec::new(),
            diff_view_staged: false,
            staged_diff_truncated: false,
            staged_diff_files: Vec::new(),
            draft_commit_message: String::new(),
            terminal_subtab: String::from("interactive"),
            subagents_subtab: String::from("subagents"),
            pty_tabs: Vec::new(),
            active_pty_id: String::new(),
            pty_output_text: String::new(),
            pty_cols: 96,
            pty_rows: 24,
            draft_pty_command: String::new(),
            agent_terminal_running: false,
            live_terminal_call_id: String::new(),
            live_terminal_stdout: String::new(),
            live_terminal_stderr: String::new(),
            live_terminal_elapsed_ms: 0,
            expanded_subagent_id: String::new(),
            active_subagent_transcript: Vec::new(),
            browser_address_input: String::from("https://"),
            active_browser_tab_key: String::new(),
            browser_page_excerpt: String::new(),
            browser_viewport_screenshot: String::new(),
            browser_viewport_data_uri: String::new(),
            browser_viewport_paint_key: 0,
            browser_click_target: String::new(),
            browser_type_target: String::new(),
            browser_type_text: String::new(),
            custom_profiles: Vec::new(),
            active_profile_name: String::new(),
            draft_profile_name: String::new(),
            draft_profile_base_mode: String::from("standard"),
            draft_profile_model_id: String::new(),
            draft_profile_instructions: String::new(),
            memories: Vec::new(),
            draft_editing_memory_id: String::new(),
            draft_memory_scope: String::from("global"),
            draft_memory_title: String::new(),
            draft_memory_content: String::new(),
            draft_memory_tags: String::new(),
            automations: Vec::new(),
            automation_runs: Vec::new(),
            draft_editing_automation_id: String::new(),
            draft_automation_name: String::new(),
            draft_automation_prompt: String::new(),
            draft_automation_interval_secs: String::from("3600"),
            draft_legacy_db_path: String::new(),
            legacy_preview_ready: false,
            legacy_preview_summary: String::new(),
            legacy_preview_warnings: String::new(),
            migration_runs: Vec::new(),
            tray_active: false,
            tray_keep_awake: false,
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
        let message_rows = message_rows_from_agent(messages);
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
        let status_text =
            build_ready_status(mode, project_rows.len(), task_rows.len(), provider_ready);

        Self {
            active_mode: mode.as_str().to_owned(),
            active_tab: WorkbenchTab::Conversation,
            theme_name: String::from("dark"),
            sidebar_visible: true,
            sidebar_search: String::new(),
            collapsed_project_ids: Vec::new(),
            active_settings_section: SettingsSection::Appearance,
            diff_split_layout: false,
            inspector_visible: false,
            active_right_panel: WorkbenchTab::Diff,
            inspector_width_px: 460,
            inspector_user_resized: false,
            activity_focus_id: String::new(),
            active_project_id,
            active_task_id,
            pending_approval_count,
            timeline_event_count,
            status_text,
            toast_message: String::new(),
            toast_tone: String::from("info"),
            toast_visible: false,
            toast_revision: 0,
            confirm_open: false,
            confirm_title: String::new(),
            confirm_message: String::new(),
            confirm_action_label: String::from("确认"),
            confirm_danger: true,
            command_palette_open: false,
            draft_prompt: String::new(),
            composer_attachments: Vec::new(),
            file_drag_hovering: false,
            composer_popup_dismissed: false,
            composer_popup_selected: 0,
            discovered_skills: Vec::new(),
            plan_mode_enabled: false,
            pending_ask_users: Vec::new(),
            ask_user_selected: Vec::new(),
            ask_user_free_texts: BTreeMap::new(),
            pending_plan_reviews: Vec::new(),
            plan_revision_feedback: String::new(),
            provider_ready,
            total_tokens: telemetry.total_tokens,
            cache_read_tokens: telemetry.cache_read_tokens,
            cache_creation_tokens: telemetry.cache_creation_tokens,
            cache_hit_label: telemetry.cache_hit_label,
            projects: project_rows,
            tasks: task_rows,
            workspace_files: Vec::new(),
            selected_file_path: String::new(),
            selected_file_content: String::new(),
            selected_file_truncated: false,
            messages: message_rows,
            timeline_entries,
            approvals: approval_rows,
            trajectory,
            git_is_repo: false,
            git_branch: String::new(),
            git_status_summary: String::from("请选择包含工作区的项目以查看 Git 状态"),
            git_diff_truncated: false,
            git_entries: Vec::new(),
            diff_files: Vec::new(),
            terminal_records,
            subagents: Vec::new(),
            domain_memory_count: 0,
            domain_milestone_count: 0,
            domain_workflow_count: 0,
            domain_asset_count: 0,
            domain_items: Vec::new(),
            providers: Vec::new(),
            detected_env_providers: Vec::new(),
            draft_provider_id: String::new(),
            draft_protocol_family: String::new(),
            draft_endpoint: String::new(),
            draft_model: String::new(),
            draft_credential_key: String::new(),
            draft_api_key: String::new(),
            editing_provider_id: String::new(),
            provider_test_status: String::new(),
            provider_testing: false,
            draft_provider_is_default: true,
            is_generating: false,
            generating_task_id: String::new(),
            streaming_reply_text: String::new(),
            streaming_reasoning_text: String::new(),
            streaming_status_label: String::new(),
            renaming_project_id: String::new(),
            renaming_task_id: String::new(),
            rename_draft: String::new(),
            editing_user_turn_index: None,
            runtime_active_mode: mode.as_str().to_owned(),
            runtime_scopes: Vec::new(),
            runtime_tools: Vec::new(),
            runtime_context_providers: Vec::new(),
            user_plugins: Vec::new(),
            draft_plugin_id: String::new(),
            draft_plugin_name: String::new(),
            draft_plugin_description: String::new(),
            draft_plugin_kind: String::from("rust_crate"),
            browser_available: false,
            browser_backend_label: format_browser_backend_label(false, "unavailable"),
            browser_tabs: Vec::new(),
            browser_host_requests: Vec::new(),
            remote_host_enabled: false,
            remote_state_label: String::from("disabled"),
            remote_pc_name: String::from("Lilia PC"),
            remote_pairing_uri: String::new(),
            remote_devices: Vec::new(),
            mcp_servers: Vec::new(),
            draft_mcp_name: String::new(),
            draft_mcp_transport: String::from("stdio"),
            draft_mcp_command: String::new(),
            draft_mcp_args: String::new(),
            draft_mcp_url: String::new(),
            draft_mcp_auth_token: String::new(),
            draft_mcp_requires_approval: true,
            hook_rules: Vec::new(),
            draft_hook_id: String::new(),
            draft_hook_event: String::from("PreToolUse"),
            draft_hook_matcher: String::from("*"),
            draft_hook_command: String::new(),
            draft_hook_args: String::new(),
            draft_skill_name: String::new(),
            draft_skill_description: String::new(),
            draft_skill_body: String::new(),
            web_search_provider: String::from("auto"),
            web_search_endpoint: String::new(),
            web_search_max_results: String::from("5"),
            web_search_api_key: String::new(),
            web_search_has_key: false,
            selected_file_dirty: false,
            selected_file_readonly: false,
            selected_file_language: String::new(),
            new_file_form_open: false,
            draft_new_file_path: String::new(),
            lsp_diagnostics: Vec::new(),
            diff_view_staged: false,
            staged_diff_truncated: false,
            staged_diff_files: Vec::new(),
            draft_commit_message: String::new(),
            terminal_subtab: String::from("interactive"),
            subagents_subtab: String::from("subagents"),
            pty_tabs: Vec::new(),
            active_pty_id: String::new(),
            pty_output_text: String::new(),
            pty_cols: 96,
            pty_rows: 24,
            draft_pty_command: String::new(),
            agent_terminal_running: false,
            live_terminal_call_id: String::new(),
            live_terminal_stdout: String::new(),
            live_terminal_stderr: String::new(),
            live_terminal_elapsed_ms: 0,
            expanded_subagent_id: String::new(),
            active_subagent_transcript: Vec::new(),
            browser_address_input: String::from("https://"),
            active_browser_tab_key: String::new(),
            browser_page_excerpt: String::new(),
            browser_viewport_screenshot: String::new(),
            browser_viewport_data_uri: String::new(),
            browser_viewport_paint_key: 0,
            browser_click_target: String::new(),
            browser_type_target: String::new(),
            browser_type_text: String::new(),
            custom_profiles: Vec::new(),
            active_profile_name: String::new(),
            draft_profile_name: String::new(),
            draft_profile_base_mode: String::from("standard"),
            draft_profile_model_id: String::new(),
            draft_profile_instructions: String::new(),
            memories: Vec::new(),
            draft_editing_memory_id: String::new(),
            draft_memory_scope: String::from("global"),
            draft_memory_title: String::new(),
            draft_memory_content: String::new(),
            draft_memory_tags: String::new(),
            automations: Vec::new(),
            automation_runs: Vec::new(),
            draft_editing_automation_id: String::new(),
            draft_automation_name: String::new(),
            draft_automation_prompt: String::new(),
            draft_automation_interval_secs: String::from("3600"),
            draft_legacy_db_path: String::new(),
            legacy_preview_ready: false,
            legacy_preview_summary: String::new(),
            legacy_preview_warnings: String::new(),
            migration_runs: Vec::new(),
            tray_active: false,
            tray_keep_awake: false,
        }
    }
}

pub fn build_ready_status(
    mode: LiliaMode,
    project_count: usize,
    task_count: usize,
    provider_ready: bool,
) -> String {
    let provider_label = if provider_ready {
        "模型服务已就绪"
    } else {
        "尚未配置模型服务"
    };
    let mode_zh = mode_label_zh(mode.as_str());
    if task_count == 0 {
        format!("{provider_label} · {mode_zh}模式 · {project_count} 个项目，暂无任务")
    } else {
        format!("{provider_label} · {mode_zh}模式 · {project_count} 个项目 · {task_count} 个任务")
    }
}

pub fn format_cache_hit_ratio(ratio: Option<f64>, total_tokens: u64) -> String {
    match ratio {
        Some(value) if value.is_finite() => {
            format!("{:.1}%", (value * 100.0).clamp(0.0, 100.0))
        }
        _ if total_tokens > 0 => String::from("0.0%"),
        _ => String::from("--"),
    }
}

pub fn message_rows_from_agent(messages: &[AgentMessage]) -> Vec<MessageRow> {
    messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let role_label = match message.role {
                AgentRole::System => "System",
                AgentRole::User => "User",
                AgentRole::Assistant => "Assistant",
                AgentRole::Tool => "Tool",
            }
            .to_owned();
            let tool_summary = match (&message.role, &message.name) {
                (AgentRole::Tool, Some(name)) => format!("Tool: {name}"),
                (AgentRole::Tool, None) => String::from("Tool output"),
                (_, Some(name)) => name.clone(),
                (_, None) if !message.parts.is_empty() => {
                    format!("{} part(s)", message.parts.len())
                }
                (_, None) => String::new(),
            };
            let content = if message.content.trim().is_empty() && !tool_summary.is_empty() {
                tool_summary.clone()
            } else {
                message.content.clone()
            };
            MessageRow {
                id: format!("msg-{index}"),
                role_label,
                content,
                tool_summary,
            }
        })
        .collect()
}

pub fn approval_rows_from_view(view: &LiliaTrajectoryView) -> Vec<ApprovalRow> {
    view.pending_approvals
        .iter()
        .map(ApprovalRow::from_request)
        .collect()
}

pub fn trajectory_rows_from_view(view: &LiliaTrajectoryView) -> Vec<TrajectoryRow> {
    let mut rows = Vec::new();
    let mut used_sequences = HashSet::new();
    let mut next_fallback = 1_u64;

    for group in &view.groups {
        for item in &group.items {
            let mut sequence = item.sequence.unwrap_or(next_fallback);
            while !used_sequences.insert(sequence) {
                sequence = sequence.saturating_add(1);
            }
            next_fallback = next_fallback.max(sequence.saturating_add(1));
            rows.push(TrajectoryRow {
                sequence,
                source_kind: group.source_kind.clone(),
                summary: item.summary.clone(),
            });
        }
    }

    rows.sort_by_key(|row| row.sequence);
    rows
}

const MAX_GIT_STATUS_ENTRIES: usize = 120;
const MAX_DIFF_FILES: usize = 60;
const MAX_DIFF_LINES_PER_FILE: usize = 200;

pub fn git_status_entries_from_snapshot(snapshot: &GitStatusSnapshot) -> Vec<GitStatusEntryRow> {
    let mut entries = Vec::new();
    for (bucket, paths) in [
        ("Staged", &snapshot.staged),
        ("Unstaged", &snapshot.unstaged),
        ("Untracked", &snapshot.untracked),
    ] {
        let prefix = match bucket {
            "Staged" => "staged",
            "Unstaged" => "unstaged",
            _ => "untracked",
        };
        for path in paths {
            if entries.len() >= MAX_GIT_STATUS_ENTRIES {
                return entries;
            }
            entries.push(GitStatusEntryRow {
                id: format!("{prefix}:{path}"),
                bucket: String::from(bucket),
                path: path.clone(),
            });
        }
    }
    entries
}

pub fn git_status_summary_text(snapshot: &GitStatusSnapshot) -> String {
    if !snapshot.is_git_repo {
        return String::from("非 Git 仓库");
    }
    let branch = snapshot.branch.as_deref().unwrap_or("游离指针");
    format!(
        "分支 {branch} · {} 已暂存 · {} 未暂存 · {} 未跟踪",
        snapshot.staged.len(),
        snapshot.unstaged.len(),
        snapshot.untracked.len()
    )
}

pub fn diff_file_rows_from_result(diff: &GitDiffResult) -> Vec<DiffFileRow> {
    diff.files
        .iter()
        .take(MAX_DIFF_FILES)
        .map(|file| {
            let mut remaining_lines = MAX_DIFF_LINES_PER_FILE;
            let mut hunks = Vec::new();
            for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                if remaining_lines == 0 {
                    break;
                }
                let take_count = hunk.lines.len().min(remaining_lines);
                remaining_lines -= take_count;
                let lines = hunk
                    .lines
                    .iter()
                    .take(take_count)
                    .enumerate()
                    .map(|(line_idx, line)| {
                        let (kind, prefix, text) = match line {
                            DiffLine::Context(text) => ("context", " ", text.as_str()),
                            DiffLine::Added(text) => ("added", "+", text.as_str()),
                            DiffLine::Removed(text) => ("removed", "-", text.as_str()),
                        };
                        DiffLineRow {
                            id: format!("{}:{hunk_idx}:{line_idx}", file.path),
                            kind: kind.to_owned(),
                            prefix: prefix.to_owned(),
                            text: text.to_owned(),
                        }
                    })
                    .collect();
                hunks.push(DiffHunkRow {
                    id: format!("{}:{hunk_idx}", file.path),
                    header: hunk.header.clone(),
                    lines,
                });
            }
            DiffFileRow {
                path: file.path.clone(),
                is_binary: file.is_binary,
                hunk_count: hunks.len(),
                hunks,
            }
        })
        .collect()
}

pub fn terminal_rows_from_task(
    messages: &[AgentMessage],
    trajectory_view: Option<&LiliaTrajectoryView>,
) -> Vec<TerminalRecordRow> {
    let mut rows = Vec::new();
    let mut seen_calls = 0usize;

    for (index, message) in messages.iter().enumerate() {
        if message.role != AgentRole::Tool {
            continue;
        }
        let is_named_terminal = message.name.as_deref() == Some("terminal.exec")
            || message
                .metadata
                .as_ref()
                .and_then(|meta| meta.get("tool"))
                .and_then(serde_json::Value::as_str)
                == Some("terminal.exec");

        let parsed_json = serde_json::from_str::<serde_json::Value>(&message.content).ok();
        let looks_like_terminal_json = parsed_json.as_ref().is_some_and(|val| {
            val.get("exit_code").is_some()
                && val.get("stdout").is_some()
                && val.get("stderr").is_some()
                && val.get("timed_out").is_some()
        });

        if !is_named_terminal && !looks_like_terminal_json {
            continue;
        }

        seen_calls += 1;
        let call_summary = message
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("call_id"))
            .and_then(serde_json::Value::as_str)
            .map(|call_id| format!("terminal.exec ({call_id})"))
            .unwrap_or_else(|| format!("terminal.exec #{seen_calls}"));

        if let Some(json_out) = parsed_json.filter(|_| looks_like_terminal_json) {
            let exit_code = json_out
                .get("exit_code")
                .and_then(serde_json::Value::as_i64);
            let timed_out = json_out
                .get("timed_out")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let truncated = json_out
                .get("truncated")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let stdout = json_out
                .get("stdout")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let stderr = json_out
                .get("stderr")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let duration_ms = json_out
                .get("duration_ms")
                .and_then(serde_json::Value::as_u64);

            let exit_label = if timed_out {
                String::from("Timed out")
            } else if let Some(code) = exit_code {
                format!("exit {code}")
            } else {
                String::from("exit --")
            };
            let is_error =
                timed_out || exit_code.is_some_and(|code| code != 0) || !stderr.trim().is_empty();
            let duration_label = match (duration_ms, truncated) {
                (Some(ms), true) => format!("{ms} ms · truncated"),
                (Some(ms), false) => format!("{ms} ms"),
                (None, true) => String::from("truncated"),
                (None, false) => String::new(),
            };

            rows.push(TerminalRecordRow {
                id: format!("term-msg-{index}"),
                call_summary,
                exit_label,
                is_error,
                stdout,
                stderr,
                duration_label,
            });
        } else {
            rows.push(TerminalRecordRow {
                id: format!("term-msg-{index}"),
                call_summary,
                exit_label: String::from("recorded"),
                is_error: false,
                stdout: message.content.clone(),
                stderr: String::new(),
                duration_label: String::new(),
            });
        }
    }

    if rows.is_empty()
        && let Some(view) = trajectory_view
    {
        for group in &view.groups {
            if group.source_kind != "tool" {
                continue;
            }
            for (idx, item) in group.items.iter().enumerate() {
                if item.summary.contains("terminal.exec") {
                    rows.push(TerminalRecordRow {
                        id: format!("term-traj-{}-{idx}", item.sequence.unwrap_or(idx as u64)),
                        call_summary: item.summary.clone(),
                        exit_label: String::from("trajectory"),
                        is_error: false,
                        stdout: String::new(),
                        stderr: String::new(),
                        duration_label: item.call_id.clone().unwrap_or_default(),
                    });
                }
            }
        }
    }

    rows
}

pub fn subagent_rows_from_nodes(nodes: &[SubagentNode]) -> Vec<SubagentRow> {
    nodes.iter().map(SubagentRow::from_node).collect()
}

pub fn domain_item_rows_from_summary(summary: &DomainSummary) -> Vec<DomainItemRow> {
    let mut items = Vec::new();
    for item in &summary.memories {
        items.push(DomainItemRow {
            id: format!("memory:{}", item.id),
            kind: String::from("Memory"),
            title: item.title.clone(),
            status: item.status.clone(),
        });
    }
    for item in &summary.milestones {
        items.push(DomainItemRow {
            id: format!("milestone:{}", item.id),
            kind: String::from("Milestone"),
            title: item.title.clone(),
            status: item.status.clone(),
        });
    }
    for item in &summary.workflows {
        items.push(DomainItemRow {
            id: format!("workflow:{}", item.id),
            kind: String::from("Workflow"),
            title: item.title.clone(),
            status: item.status.clone(),
        });
    }
    items
}

pub fn provider_rows_from_profiles(profiles: &[LiliaProviderProfile]) -> Vec<ProviderProfileRow> {
    profiles
        .iter()
        .map(ProviderProfileRow::from_profile)
        .collect()
}

pub fn detected_env_rows_from_harness(
    detected: &[DetectedEnvProvider],
) -> Vec<DetectedEnvProviderRow> {
    detected
        .iter()
        .map(DetectedEnvProviderRow::from_detected)
        .collect()
}

pub fn runtime_scope_rows_from_introspection(
    introspection: &RuntimeIntrospection,
) -> Vec<RuntimeScopeRow> {
    introspection
        .scopes
        .iter()
        .map(RuntimeScopeRow::from_summary)
        .collect()
}

pub fn runtime_tool_rows_from_introspection(
    introspection: &RuntimeIntrospection,
) -> Vec<RuntimeToolRow> {
    introspection
        .registered_tools
        .iter()
        .map(|name| RuntimeToolRow { name: name.clone() })
        .collect()
}

pub fn context_provider_rows_from_introspection(
    introspection: &RuntimeIntrospection,
) -> Vec<ContextProviderRow> {
    introspection
        .mounted_context_providers
        .iter()
        .map(|id| ContextProviderRow { id: id.clone() })
        .collect()
}

pub fn user_plugin_rows_from_summaries(plugins: &[UserPluginSummary]) -> Vec<UserPluginRow> {
    plugins.iter().map(UserPluginRow::from_summary).collect()
}

pub fn format_browser_backend_label(available: bool, backend_name: &str) -> String {
    if !available || backend_name.trim().is_empty() || backend_name == "unavailable" {
        String::from("未连接可用浏览器")
    } else {
        backend_name.to_owned()
    }
}

pub fn browser_tab_rows_from_states(states: &[BrowserState]) -> Vec<BrowserTabRow> {
    states.iter().map(BrowserTabRow::from_state).collect()
}

pub fn browser_host_request_rows_from_requests(
    requests: &[BrowserHostRequest],
) -> Vec<BrowserHostRequestRow> {
    requests
        .iter()
        .map(BrowserHostRequestRow::from_request)
        .collect()
}

pub fn remote_device_rows_from_status(status: &RemoteControlStatus) -> Vec<RemoteDeviceRow> {
    status
        .paired_devices
        .iter()
        .map(RemoteDeviceRow::from_summary)
        .collect()
}

pub fn task_status_label(status: ProductTaskStatus) -> &'static str {
    match status {
        ProductTaskStatus::Draft => "Draft",
        ProductTaskStatus::Waiting => "Waiting",
        ProductTaskStatus::Running => "Running",
        ProductTaskStatus::Blocked => "Blocked",
        ProductTaskStatus::Done => "Done",
        ProductTaskStatus::Cancelled => "Cancelled",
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

pub fn message_role_label_zh(role: &str) -> &str {
    match role {
        "User" => "我",
        "Assistant" => "LiliaCode",
        "System" => "系统",
        "Tool" => "工具",
        other => other,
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
    normalize_right_panel(store.active_right_panel().get())
}

pub fn has_blocking_interaction(store: Store<WorkbenchStore>) -> bool {
    !store.approvals().get().is_empty()
        || !store.pending_plan_reviews().get().is_empty()
        || !store.pending_ask_users().get().is_empty()
}

pub fn has_blocking_interaction_untracked(store: Store<WorkbenchStore>) -> bool {
    !store.approvals().get_untracked().is_empty()
        || !store.pending_plan_reviews().get_untracked().is_empty()
        || !store.pending_ask_users().get_untracked().is_empty()
}
