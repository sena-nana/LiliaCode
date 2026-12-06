use std::collections::BTreeMap;

use lilia_harness::{
    DetectedEnvProvider, LiliaMode, LiliaProviderProfile, LiliaTrajectoryView,
    RuntimeIntrospection, RuntimeScopeSummary, UserPluginSummary, has_provider_credential,
    is_local_keyless_endpoint,
};
use nana_ui::runtime::view::Store;

use super::SettingsSection;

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
    pub connected: bool,
    pub tool_names: Vec<String>,
    pub last_error: String,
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
pub struct PermissionRuleRow {
    pub id: String,
    pub action: String,
    pub tool_pattern: String,
    pub scope_summary: String,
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
    pub started_at_label: String,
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub enum ProviderTestStatus {
    #[default]
    Idle,
    Testing(String),
    Ok(String),
    Err(String),
}

impl ProviderTestStatus {
    pub fn is_testing(&self) -> bool {
        matches!(self, Self::Testing(_))
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }

    pub fn is_err(&self) -> bool {
        matches!(self, Self::Err(_))
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Testing(msg) | Self::Ok(msg) | Self::Err(msg) => Some(msg.as_str()),
        }
    }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetrySnapshot {
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_hit_label: String,
    pub estimated_cost_label: String,
    pub context_utilization_label: String,
    pub context_utilization_bp: u16,
}

impl TelemetrySnapshot {
    pub fn from_view(view: Option<&LiliaTrajectoryView>) -> Self {
        let Some(view) = view else {
            return Self {
                total_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_hit_label: String::from("--"),
                estimated_cost_label: String::from("--"),
                context_utilization_label: String::from("--"),
                context_utilization_bp: 0,
            };
        };
        let total_tokens = view.total_tokens();
        let cache_read_tokens = view.cache_read_tokens();
        let cache_creation_tokens = view.cache_creation_tokens();
        let cache_hit_label = format_cache_hit_ratio(view.cache_hit_ratio(), total_tokens);
        let estimated_cost_label = match view.total_cost_usd() {
            Some(cost) if cost.is_finite() => {
                if cost < 0.01 && cost > 0.0 {
                    format!("${cost:.4}")
                } else {
                    format!("${cost:.2}")
                }
            }
            _ => String::from("--"),
        };
        let (context_utilization_label, context_utilization_bp) = match view.context_utilization {
            Some(ratio) if ratio.is_finite() => {
                let pct = (ratio * 100.0).clamp(0.0, 200.0);
                let bp = (ratio * 10_000.0).round().clamp(0.0, 20_000.0) as u16;
                let label = if let Some(cw) = view.context_window.filter(|&w| w > 0) {
                    format!("{pct:.0}% ({}k)", cw / 1_000)
                } else {
                    format!("{pct:.0}%")
                };
                (label, bp)
            }
            _ => (String::from("--"), 0),
        };
        Self {
            total_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            cache_hit_label,
            estimated_cost_label,
            context_utilization_label,
            context_utilization_bp,
        }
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

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SettingsStore {
    pub active_settings_section: SettingsSection,
    pub provider_ready: bool,
    pub providers: Vec<ProviderProfileRow>,
    pub detected_env_providers: Vec<DetectedEnvProviderRow>,
    pub draft_provider_id: String,
    pub draft_protocol_family: String,
    pub draft_endpoint: String,
    pub draft_model: String,
    pub draft_api_key: String,
    pub editing_provider_id: String,
    pub provider_test_state: ProviderTestStatus,
    pub provider_models_loading: bool,
    pub discovered_provider_models: Vec<String>,
    pub provider_models_error: String,
    pub draft_provider_is_default: bool,
    pub draft_provider_models: Vec<String>,
    pub draft_provider_model_input: String,
    pub draft_provider_proxy_url: String,
    pub draft_provider_custom_headers: String,
    pub draft_provider_context_window: String,
    pub provider_models_by_id: BTreeMap<String, Vec<String>>,
    pub permission_rules: Vec<PermissionRuleRow>,
    pub draft_permission_action: String,
    pub draft_permission_tool: String,
    pub draft_permission_pattern: String,
    pub draft_editing_profile_name: String,
    pub draft_profile_name: String,
    pub draft_profile_base_mode: String,
    pub draft_profile_model_id: String,
    pub draft_profile_instructions: String,
    pub web_search_provider: String,
    pub web_search_endpoint: String,
    pub web_search_max_results: String,
    pub web_search_api_key: String,
    pub web_search_has_key: bool,
    pub mcp_servers: Vec<McpServerRow>,
    pub draft_mcp_editing_name: String,
    pub draft_mcp_editing_scope: String,
    pub draft_mcp_scope: String,
    pub draft_mcp_enabled: bool,
    pub draft_mcp_name: String,
    pub draft_mcp_transport: String,
    pub draft_mcp_command: String,
    pub draft_mcp_args: String,
    pub draft_mcp_cwd: String,
    pub draft_mcp_env: String,
    pub draft_mcp_url: String,
    pub draft_mcp_headers: String,
    pub draft_mcp_auth_token: String,
    pub draft_mcp_requires_approval: bool,
    pub hook_rules: Vec<HookRuleRow>,
    pub draft_editing_hook_id: String,
    pub draft_hook_scope: String,
    pub draft_hook_enabled: bool,
    pub draft_hook_id: String,
    pub draft_hook_event: String,
    pub draft_hook_matcher: String,
    pub draft_hook_command: String,
    pub draft_hook_args: String,
    pub draft_editing_skill_name: String,
    pub draft_editing_skill_scope: String,
    pub draft_skill_scope: String,
    pub draft_skill_name: String,
    pub draft_skill_description: String,
    pub draft_skill_body: String,
    pub preview_skill_name: String,
    pub preview_skill_source: String,
    pub preview_skill_description: String,
    pub preview_skill_body: String,
    pub runtime_active_mode: String,
    pub runtime_scopes: Vec<RuntimeScopeRow>,
    pub runtime_tools: Vec<RuntimeToolRow>,
    pub runtime_context_providers: Vec<ContextProviderRow>,
    pub user_plugins: Vec<UserPluginRow>,
    pub draft_plugin_id: String,
    pub draft_plugin_name: String,
    pub draft_plugin_description: String,
    pub draft_plugin_kind: String,
    pub memories: Vec<MemoryItemRow>,
    pub memory_search_query: String,
    pub memory_scope_filter: String,
    pub draft_editing_memory_id: String,
    pub draft_memory_scope: String,
    pub draft_memory_title: String,
    pub draft_memory_content: String,
    pub draft_memory_tags: String,
    pub automations: Vec<AutomationItemRow>,
    pub automation_runs: Vec<AutomationRunRow>,
    pub automation_schedules: BTreeMap<String, String>,
    pub automation_run_tasks: BTreeMap<String, String>,
    pub running_automation_id: String,
    pub draft_editing_automation_id: String,
    pub draft_automation_name: String,
    pub draft_automation_prompt: String,
    pub draft_automation_schedule_kind: String,
    pub draft_automation_interval_secs: String,
    pub draft_automation_cron_expr: String,
    pub draft_automation_permission_mode: String,
    pub draft_automation_project_id: String,
    pub draft_legacy_db_path: String,
    pub legacy_preview_ready: bool,
    pub legacy_preview_summary: String,
    pub legacy_preview_warnings: String,
    pub migration_runs: Vec<MigrationRunRow>,
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_hit_label: String,
    pub estimated_cost_label: String,
    pub context_utilization_label: String,
    pub context_utilization_bp: u16,
    pub remote_require_hmac: bool,
    pub lilia_home_path: String,
}

impl SettingsStore {
    pub fn initial(mode: LiliaMode) -> Self {
        Self {
            active_settings_section: SettingsSection::Appearance,
            provider_ready: false,
            providers: Vec::new(),
            detected_env_providers: Vec::new(),
            draft_provider_id: String::new(),
            draft_protocol_family: String::from("openai.chat-completions"),
            draft_endpoint: String::new(),
            draft_model: String::new(),
            draft_api_key: String::new(),
            editing_provider_id: String::new(),
            provider_test_state: ProviderTestStatus::Idle,
            provider_models_loading: false,
            discovered_provider_models: Vec::new(),
            provider_models_error: String::new(),
            draft_provider_is_default: true,
            draft_provider_models: Vec::new(),
            draft_provider_model_input: String::new(),
            draft_provider_proxy_url: String::new(),
            draft_provider_custom_headers: String::new(),
            draft_provider_context_window: String::new(),
            provider_models_by_id: BTreeMap::new(),
            permission_rules: Vec::new(),
            draft_permission_action: String::from("allow"),
            draft_permission_tool: String::new(),
            draft_permission_pattern: String::new(),
            draft_editing_profile_name: String::new(),
            draft_profile_name: String::new(),
            draft_profile_base_mode: String::from("standard"),
            draft_profile_model_id: String::new(),
            draft_profile_instructions: String::new(),
            web_search_provider: String::from("auto"),
            web_search_endpoint: String::new(),
            web_search_max_results: String::from("5"),
            web_search_api_key: String::new(),
            web_search_has_key: false,
            mcp_servers: Vec::new(),
            draft_mcp_editing_name: String::new(),
            draft_mcp_editing_scope: String::from("global"),
            draft_mcp_scope: String::from("global"),
            draft_mcp_enabled: true,
            draft_mcp_name: String::new(),
            draft_mcp_transport: String::from("stdio"),
            draft_mcp_command: String::new(),
            draft_mcp_args: String::new(),
            draft_mcp_cwd: String::new(),
            draft_mcp_env: String::new(),
            draft_mcp_url: String::new(),
            draft_mcp_headers: String::new(),
            draft_mcp_auth_token: String::new(),
            draft_mcp_requires_approval: true,
            hook_rules: Vec::new(),
            draft_editing_hook_id: String::new(),
            draft_hook_scope: String::from("global"),
            draft_hook_enabled: true,
            draft_hook_id: String::new(),
            draft_hook_event: String::from("PreToolUse"),
            draft_hook_matcher: String::from("*"),
            draft_hook_command: String::new(),
            draft_hook_args: String::new(),
            draft_editing_skill_name: String::new(),
            draft_editing_skill_scope: String::from("global"),
            draft_skill_scope: String::from("global"),
            draft_skill_name: String::new(),
            draft_skill_description: String::new(),
            draft_skill_body: String::new(),
            preview_skill_name: String::new(),
            preview_skill_source: String::new(),
            preview_skill_description: String::new(),
            preview_skill_body: String::new(),
            runtime_active_mode: mode.as_str().to_owned(),
            runtime_scopes: Vec::new(),
            runtime_tools: Vec::new(),
            runtime_context_providers: Vec::new(),
            user_plugins: Vec::new(),
            draft_plugin_id: String::new(),
            draft_plugin_name: String::new(),
            draft_plugin_description: String::new(),
            draft_plugin_kind: String::from("rust_crate"),
            memories: Vec::new(),
            memory_search_query: String::new(),
            memory_scope_filter: String::from("all"),
            draft_editing_memory_id: String::new(),
            draft_memory_scope: String::from("global"),
            draft_memory_title: String::new(),
            draft_memory_content: String::new(),
            draft_memory_tags: String::new(),
            automations: Vec::new(),
            automation_runs: Vec::new(),
            automation_schedules: BTreeMap::new(),
            automation_run_tasks: BTreeMap::new(),
            running_automation_id: String::new(),
            draft_editing_automation_id: String::new(),
            draft_automation_name: String::new(),
            draft_automation_prompt: String::new(),
            draft_automation_schedule_kind: String::from("interval"),
            draft_automation_interval_secs: String::from("3600"),
            draft_automation_cron_expr: String::new(),
            draft_automation_permission_mode: String::from("ask"),
            draft_automation_project_id: String::new(),
            draft_legacy_db_path: String::new(),
            legacy_preview_ready: false,
            legacy_preview_summary: String::new(),
            legacy_preview_warnings: String::new(),
            migration_runs: Vec::new(),
            total_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_hit_label: String::from("--"),
            estimated_cost_label: String::from("--"),
            context_utilization_label: String::from("--"),
            context_utilization_bp: 0,
            remote_require_hmac: false,
            lilia_home_path: default_lilia_home_display(),
        }
    }
}

fn default_lilia_home_display() -> String {
    if let Ok(home) = std::env::var("LILIA_HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            return std::path::PathBuf::from(trimmed)
                .join(".lilia")
                .to_string_lossy()
                .into_owned();
        }
    }
    String::from("~/.lilia")
}
