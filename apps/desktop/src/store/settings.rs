use std::collections::BTreeMap;

use lilia_harness::{
    DetectedEnvProvider, LiliaMode, LiliaModelLimits, LiliaProviderProfile, LiliaTrajectoryView,
    McpOAuthConfig, McpServerConfig, McpTransportConfig, PluginConsent, PluginContents,
    PluginStart, ProjectCommand, RuntimeIntrospection, RuntimeScopeSummary, UserPluginSummary,
    has_provider_credential, is_local_keyless_endpoint, sends_sign_in_unencrypted,
};
use nana_ui::runtime::view::{Store, StorePath};

use super::{SettingsSection, WorkbenchStore, WorkbenchStoreStoreFields, WorktreeRow};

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
    /// One of a project does not start until the user allows it.
    pub allowed: bool,
    /// What signs in to it is sent to another computer unencrypted.
    pub sign_in_readable: bool,
    pub tool_names: Vec<String>,
    pub last_error: String,
    /// The definition behind this row if it belongs to the project, which a click allows.
    pub shown: Option<ProjectCommand>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct HookRuleRow {
    pub id: String,
    pub event: String,
    pub matcher: String,
    pub command: String,
    pub args_text: String,
    pub enabled: bool,
    /// One of a project stays off until the user allows it.
    pub allowed: bool,
    pub scope: String,
    /// The definition behind this row if it belongs to the project, which a click allows.
    pub shown: Option<ProjectCommand>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebSearchSettingsState {
    pub provider: String,
    pub endpoint_override: String,
    pub max_results: String,
    pub has_api_key: bool,
}

/// What the user entered, as one unit: a typed key belongs to the chosen provider and its address.
#[derive(Clone, PartialEq, Eq)]
pub struct WebSearchForm {
    pub provider: String,
    pub endpoint: String,
    pub max_results: String,
    pub api_key: String,
}

impl std::fmt::Debug for WebSearchForm {
    /// Without the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSearchForm")
            .field("provider", &self.provider)
            .field("endpoint", &self.endpoint)
            .field("max_results", &self.max_results)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct PermissionRuleRow {
    pub id: String,
    pub action: String,
    pub tool_pattern: String,
    pub command_prefix: String,
    pub path_glob: String,
    pub enabled: bool,
    pub scope_summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct McpServerExtra {
    pub resource_count: usize,
    pub prompt_count: usize,
    pub resource_tags: Vec<String>,
    pub prompt_tags: Vec<String>,
    pub resource_items: Vec<(String, String)>,
    pub prompt_items: Vec<(String, String)>,
    pub stderr_tail: Vec<String>,
    pub timeout_ms: u64,
    pub auth_header: String,
    pub auth_scheme: String,
    pub has_oauth: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct McpElicitationFieldRow {
    pub name: String,
    pub title: String,
    pub field_type: String,
    pub description: String,
    pub required: bool,
    pub enum_options: Vec<String>,
    pub default_value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct McpElicitationRow {
    /// The directory of the server; servers of several directories may share a name.
    pub directory: Option<std::path::PathBuf>,
    pub key: String,
    pub server_name: String,
    pub request_id_json: String,
    pub message: String,
    pub schema_preview: String,
    pub fields: Vec<McpElicitationFieldRow>,
    /// The conversations that may have caused it, or none if it did not come from one.
    pub conversations: Vec<String>,
    pub received_at_ms: u64,
}

impl McpElicitationRow {
    /// Whether to ask in `conversation`, given the one that is `active`.
    pub fn concerns(&self, conversation: &str, active: &str) -> bool {
        if self.conversations.is_empty() {
            conversation == active
        } else {
            self.conversations.iter().any(|id| id == conversation)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SkillDetailRow {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: String,
    pub enabled: bool,
    pub allowed_tools_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SkillParseWarningRow {
    pub path: String,
    pub scope: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct HookRuleExtra {
    pub matcher_kind: String,
    pub timeout_ms: u64,
    pub cwd: String,
    pub env_text: String,
    pub kind: String,
    pub url: String,
    pub prompt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct CustomProfileExtra {
    pub tool_allowlist_summary: String,
    pub context_providers_summary: String,
    pub max_steps_label: String,
    pub default_permission_mode_label: String,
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Store)]
pub struct DraftProviderModelRow {
    pub id: String,
    pub enabled: bool,
    pub context_window: String,
    pub max_output: String,
}

impl DraftProviderModelRow {
    pub fn new(id: String, enabled: bool, limits: LiliaModelLimits) -> Self {
        let to_text = |value: Option<u64>| value.map(|v| v.to_string()).unwrap_or_default();
        Self {
            id,
            enabled,
            context_window: to_text(limits.context_window),
            max_output: to_text(limits.max_output_tokens),
        }
    }

    pub fn limits(&self) -> Result<LiliaModelLimits, InvalidTokenLimit> {
        Ok(LiliaModelLimits {
            context_window: parse_token_limit(&self.context_window)?,
            max_output_tokens: parse_token_limit(&self.max_output)?,
        })
    }

    pub fn limits_valid(&self) -> bool {
        !self.enabled || self.limits().is_ok()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderDraftSnapshot {
    pub id: String,
    pub label: String,
    pub protocol_family: String,
    pub endpoint: String,
    pub api_key: String,
    pub is_default: bool,
    pub models: Vec<DraftProviderModelRow>,
    pub proxy_url: String,
    pub custom_headers: String,
    pub fallback_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ProviderProfileRow {
    pub id: String,
    pub label: String,
    pub protocol_family: String,
    pub endpoint: String,
    pub model: String,
    pub models: Vec<String>,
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
            models: if profile.models.is_empty() {
                vec![profile.model.clone()]
            } else {
                profile.models.clone()
            },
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
pub struct PromptLayerRow {
    pub segment_id: String,
    pub label: String,
    pub placement: String,
    pub estimated_tokens: u64,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct UserPluginRow {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub path: String,
    pub valid: bool,
    pub errors_summary: String,
    pub disabled: bool,
    pub start: Option<PluginStart>,
    pub consent: PluginConsent,
    pub contents: PluginContents,
}

impl UserPluginRow {
    pub fn from_summary(summary: &UserPluginSummary) -> Self {
        Self {
            plugin_id: summary.plugin_id.clone(),
            name: summary.name.clone(),
            version: summary.version.clone(),
            path: summary.path.clone(),
            valid: summary.valid,
            errors_summary: summary.shown_errors.join("\n"),
            disabled: summary.disabled,
            start: summary.start.clone(),
            consent: summary.consent,
            contents: summary.contents.clone(),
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsEditor {
    #[default]
    None,
    Mcp,
    Skill,
    Hook,
    Profile,
    PermissionRule,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct SettingsStore {
    pub active_settings_section: SettingsSection,
    pub active_editor: SettingsEditor,
    pub capabilities_subtab: String,
    /// `None` until it was read.
    pub agent_catalog: Option<lilia_harness::AgentCatalog>,
    /// By its key.
    pub expanded_agent: String,
    pub shows_all_agent_tools: bool,
    pub advanced_subtab: String,
    /// `None` until the list was opened.
    pub worktrees: Option<Vec<WorktreeRow>>,
    pub global_usage: super::GlobalUsageOverview,
    pub provider_ready: bool,
    pub providers: Vec<ProviderProfileRow>,
    pub detected_env_providers: Vec<DetectedEnvProviderRow>,
    pub draft_provider_id: String,
    pub draft_provider_label: String,
    pub provider_advanced_open: bool,
    pub draft_protocol_family: String,
    pub draft_endpoint: String,
    pub draft_api_key: String,
    pub editing_provider_id: String,
    pub provider_test_state: ProviderTestStatus,
    pub provider_models_loading: bool,
    pub provider_models_error: String,
    pub draft_provider_is_default: bool,
    pub draft_provider_model_rows: Vec<DraftProviderModelRow>,
    pub draft_provider_model_input: String,
    pub draft_provider_proxy_url: String,
    pub draft_provider_custom_headers: String,
    pub draft_provider_fallback_id: String,
    pub provider_draft_open: bool,
    pub provider_catalog_open: bool,
    pub draft_provider_baseline: ProviderDraftSnapshot,
    pub provider_models_by_id: BTreeMap<String, Vec<String>>,
    pub permission_rules: Vec<PermissionRuleRow>,
    pub draft_editing_permission_rule_id: String,
    pub draft_permission_action: String,
    pub draft_permission_tool: String,
    pub draft_permission_command_prefix: String,
    pub draft_permission_path_glob: String,
    pub draft_permission_enabled: bool,
    pub draft_editing_profile_name: String,
    pub draft_profile_name: String,
    pub draft_profile_display_name: String,
    pub draft_profile_base_mode: String,
    pub draft_profile_model_id: String,
    pub draft_profile_instructions: String,
    pub draft_profile_tool_allowlist: String,
    pub draft_profile_context_providers: String,
    pub draft_profile_max_steps: String,
    pub draft_profile_default_permission_mode: String,
    pub custom_profile_extras: BTreeMap<String, CustomProfileExtra>,
    pub web_search_provider: String,
    pub web_search_endpoint: String,
    pub web_search_max_results: String,
    pub web_search_api_key: String,
    /// Whether there is one for the provider in the form. `None` until that is known.
    pub web_search_has_key: Option<bool>,
    pub saved_web_search: WebSearchSettingsState,
    pub mcp_servers: Vec<McpServerRow>,
    pub mcp_extras: BTreeMap<String, McpServerExtra>,
    pub expanded_mcp_stderr: Vec<String>,
    pub expanded_mcp_catalog: Vec<String>,
    pub mcp_elicitations: Vec<McpElicitationRow>,
    pub mcp_elicitation_inputs: BTreeMap<String, String>,
    pub mcp_elicitation_field_values: BTreeMap<String, BTreeMap<String, String>>,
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
    pub draft_mcp_auth_header: String,
    pub draft_mcp_auth_scheme: String,
    pub draft_mcp_timeout_ms: String,
    pub draft_mcp_oauth_client_id: String,
    pub draft_mcp_oauth_auth_url: String,
    pub draft_mcp_oauth_token_url: String,
    pub draft_mcp_oauth_scopes: String,
    pub draft_mcp_import_path: String,
    pub draft_mcp_requires_approval: bool,
    pub hook_rules: Vec<HookRuleRow>,
    pub hook_extras: BTreeMap<String, HookRuleExtra>,
    pub draft_editing_hook_id: String,
    pub draft_hook_editing_scope: String,
    pub draft_hook_scope: String,
    pub draft_hook_enabled: bool,
    pub draft_hook_id: String,
    pub draft_hook_event: String,
    pub draft_hook_matcher: String,
    pub draft_hook_matcher_kind: String,
    pub draft_hook_kind: String,
    pub draft_hook_url: String,
    pub draft_hook_prompt: String,
    pub draft_hook_command: String,
    pub draft_hook_args: String,
    pub draft_hook_cwd: String,
    pub draft_hook_env: String,
    pub draft_hook_timeout_ms: String,
    pub draft_hook_test_tool: String,
    pub draft_hook_test_input: String,
    pub draft_hook_test_execute: bool,
    pub hook_dry_run_summary: String,
    pub hook_dry_run_ok: bool,
    pub draft_hook_import_path: String,
    pub skill_details: Vec<SkillDetailRow>,
    pub skill_warnings: Vec<SkillParseWarningRow>,
    pub pending_delete_skill_name: String,
    pub pending_delete_skill_scope: String,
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
    pub user_plugins_unread: bool,
    pub draft_plugin_id: String,
    pub draft_plugin_name: String,
    pub draft_plugin_description: String,
    pub draft_plugin_kind: String,
    pub isolation_support: Option<lilia_harness::IsolationSupport>,
    pub isolation_enabled: bool,
    pub isolation_network_allowed: bool,
    pub draft_isolation_writable_paths: String,
    pub saved_isolation_writable_paths: String,
    /// What a run of the built-in workflow may cost, in US dollars.
    pub draft_flow_cost_limit: String,
    pub saved_flow_cost_limit: String,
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
    pub prompt_model_id: String,
    pub prompt_model_family: String,
    pub prompt_prefix_hash: String,
    pub prompt_prefix_tokens: u64,
    pub prompt_tool_tokens: u64,
    pub prompt_plan_mode_active: bool,
    pub prompt_layers: Vec<PromptLayerRow>,
    pub prompt_preview_expanded: bool,
    pub remote_require_hmac: bool,
    pub draft_remote_pc_name: String,
    pub draft_remote_port: String,
    pub remote_configured_port: u16,
    pub autostart_enabled: bool,
    pub autostart_error: String,
    pub update_checking: bool,
    pub update_checked: bool,
    pub update_available: bool,
    pub update_latest_version: String,
    pub update_release_url: String,
    pub update_release_notes: String,
    pub update_error: String,
    pub keyring_checked: bool,
    pub keyring_available: bool,
    pub keyring_backend: String,
    pub keyring_error: String,
    pub lilia_home_path: String,
}

impl SettingsStore {
    pub fn initial(mode: LiliaMode) -> Self {
        let default_providers = lilia_harness::LiliaProfileSpec::default_for_mode(mode)
            .enabled_context_providers
            .join(", ");
        Self {
            active_settings_section: SettingsSection::Appearance,
            active_editor: SettingsEditor::None,
            capabilities_subtab: String::from("mcp"),
            agent_catalog: None,
            expanded_agent: String::new(),
            shows_all_agent_tools: false,
            advanced_subtab: String::from("profiles"),
            worktrees: None,
            global_usage: super::GlobalUsageOverview::empty_grid_now(),
            provider_ready: false,
            providers: Vec::new(),
            detected_env_providers: Vec::new(),
            draft_provider_id: String::new(),
            draft_provider_label: String::new(),
            provider_advanced_open: false,
            draft_protocol_family: String::from("openai.chat-completions"),
            draft_endpoint: String::new(),
            draft_api_key: String::new(),
            editing_provider_id: String::new(),
            provider_test_state: ProviderTestStatus::Idle,
            provider_models_loading: false,
            provider_models_error: String::new(),
            draft_provider_is_default: true,
            draft_provider_model_rows: Vec::new(),
            draft_provider_model_input: String::new(),
            draft_provider_proxy_url: String::new(),
            draft_provider_custom_headers: String::new(),
            draft_provider_fallback_id: String::new(),
            provider_draft_open: false,
            provider_catalog_open: false,
            draft_provider_baseline: ProviderDraftSnapshot::default(),
            provider_models_by_id: BTreeMap::new(),
            permission_rules: Vec::new(),
            draft_editing_permission_rule_id: String::new(),
            draft_permission_action: String::from("allow"),
            draft_permission_tool: String::new(),
            draft_permission_command_prefix: String::new(),
            draft_permission_path_glob: String::new(),
            draft_permission_enabled: true,
            draft_editing_profile_name: String::new(),
            draft_profile_name: String::new(),
            draft_profile_display_name: String::new(),
            draft_profile_base_mode: String::from("standard"),
            draft_profile_model_id: String::new(),
            draft_profile_instructions: String::new(),
            draft_profile_tool_allowlist: String::new(),
            draft_profile_context_providers: default_providers,
            draft_profile_max_steps: String::new(),
            draft_profile_default_permission_mode: String::new(),
            custom_profile_extras: BTreeMap::new(),
            web_search_provider: String::from("auto"),
            web_search_endpoint: String::new(),
            web_search_max_results: String::from("5"),
            web_search_api_key: String::new(),
            web_search_has_key: None,
            saved_web_search: WebSearchSettingsState {
                provider: String::from("auto"),
                endpoint_override: String::new(),
                max_results: String::from("5"),
                has_api_key: false,
            },
            mcp_servers: Vec::new(),
            mcp_extras: BTreeMap::new(),
            expanded_mcp_stderr: Vec::new(),
            expanded_mcp_catalog: Vec::new(),
            mcp_elicitations: Vec::new(),
            mcp_elicitation_inputs: BTreeMap::new(),
            mcp_elicitation_field_values: BTreeMap::new(),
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
            draft_mcp_auth_header: String::new(),
            draft_mcp_auth_scheme: String::new(),
            draft_mcp_timeout_ms: String::from("30000"),
            draft_mcp_oauth_client_id: String::new(),
            draft_mcp_oauth_auth_url: String::new(),
            draft_mcp_oauth_token_url: String::new(),
            draft_mcp_oauth_scopes: String::new(),
            draft_mcp_import_path: String::new(),
            draft_mcp_requires_approval: true,
            hook_rules: Vec::new(),
            hook_extras: BTreeMap::new(),
            draft_editing_hook_id: String::new(),
            draft_hook_editing_scope: String::from("global"),
            draft_hook_scope: String::from("global"),
            draft_hook_enabled: true,
            draft_hook_id: String::new(),
            draft_hook_event: String::from("PreToolUse"),
            draft_hook_matcher: String::from("*"),
            draft_hook_matcher_kind: String::from("glob"),
            draft_hook_kind: String::from("command"),
            draft_hook_url: String::new(),
            draft_hook_prompt: String::new(),
            draft_hook_command: String::new(),
            draft_hook_args: String::new(),
            draft_hook_cwd: String::new(),
            draft_hook_env: String::new(),
            draft_hook_timeout_ms: String::from("10000"),
            draft_hook_test_tool: String::new(),
            draft_hook_test_input: String::new(),
            draft_hook_test_execute: false,
            hook_dry_run_summary: String::new(),
            hook_dry_run_ok: false,
            draft_hook_import_path: String::new(),
            skill_details: Vec::new(),
            skill_warnings: Vec::new(),
            pending_delete_skill_name: String::new(),
            pending_delete_skill_scope: String::new(),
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
            user_plugins_unread: false,
            draft_plugin_id: String::new(),
            draft_plugin_name: String::new(),
            draft_plugin_description: String::new(),
            draft_plugin_kind: String::from("rust_crate"),
            isolation_support: None,
            isolation_enabled: false,
            isolation_network_allowed: false,
            draft_isolation_writable_paths: String::new(),
            saved_isolation_writable_paths: String::new(),
            draft_flow_cost_limit: String::new(),
            saved_flow_cost_limit: String::new(),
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
            prompt_model_id: String::new(),
            prompt_model_family: String::new(),
            prompt_prefix_hash: String::new(),
            prompt_prefix_tokens: 0,
            prompt_tool_tokens: 0,
            prompt_plan_mode_active: false,
            prompt_layers: Vec::new(),
            prompt_preview_expanded: false,
            remote_require_hmac: false,
            draft_remote_pc_name: String::from("Lilia PC"),
            draft_remote_port: String::from("41478"),
            remote_configured_port: 41478,
            autostart_enabled: false,
            autostart_error: String::new(),
            update_checking: false,
            update_checked: false,
            update_available: false,
            update_latest_version: String::new(),
            update_release_url: String::new(),
            update_release_notes: String::new(),
            update_error: String::new(),
            keyring_checked: false,
            keyring_available: true,
            keyring_backend: String::new(),
            keyring_error: String::new(),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidTokenLimit;

pub fn parse_token_limit(raw: &str) -> Result<Option<u64>, InvalidTokenLimit> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0)
        .map(Some)
        .ok_or(InvalidTokenLimit)
}

pub fn provider_draft_snapshot(store: Store<WorkbenchStore>) -> ProviderDraftSnapshot {
    let settings = store.settings();
    ProviderDraftSnapshot {
        id: settings.draft_provider_id().get(),
        label: settings.draft_provider_label().get(),
        protocol_family: settings.draft_protocol_family().get(),
        endpoint: settings.draft_endpoint().get(),
        api_key: settings.draft_api_key().get(),
        is_default: settings.draft_provider_is_default().get(),
        models: settings.draft_provider_model_rows().get(),
        proxy_url: settings.draft_provider_proxy_url().get(),
        custom_headers: settings.draft_provider_custom_headers().get(),
        fallback_id: settings.draft_provider_fallback_id().get(),
    }
}

/// Tracked: whether the hook form lacks what its kind of hook has to run.
pub fn draft_hook_action_missing(store: Store<WorkbenchStore>) -> bool {
    let settings = store.settings();
    match settings.draft_hook_kind().get().as_str() {
        "http" => settings.draft_hook_url().get().trim().is_empty(),
        "prompt" => settings.draft_hook_prompt().get().trim().is_empty(),
        _ => settings.draft_hook_command().get().trim().is_empty(),
    }
}

/// Tracked: whether the server form would send what signs in to another computer unencrypted.
pub fn draft_mcp_sign_in_readable(store: Store<WorkbenchStore>) -> bool {
    let settings = store.settings();
    if !matches!(
        settings.draft_mcp_transport().get().as_str(),
        "http" | "sse"
    ) {
        return false;
    }
    let mut server = McpServerConfig::http("", settings.draft_mcp_url().get().trim());
    let has_token = !settings.draft_mcp_auth_token().get().trim().is_empty() || {
        let name = settings.draft_mcp_editing_name().get();
        let scope = settings.draft_mcp_editing_scope().get();
        settings.mcp_servers().with(|rows| {
            rows.iter()
                .any(|row| row.name == name && row.scope == scope && row.has_auth_token)
        })
    };
    if let McpTransportConfig::Http {
        headers,
        auth_credential_key,
        ..
    } = &mut server.transport
    {
        *headers = parse_kv_lines(&settings.draft_mcp_headers().get(), ':');
        *auth_credential_key = has_token.then(String::new);
    }
    if !settings.draft_mcp_oauth_client_id().get().trim().is_empty() {
        server.oauth = Some(McpOAuthConfig {
            auth_url: Some(settings.draft_mcp_oauth_auth_url().get()),
            token_url: Some(settings.draft_mcp_oauth_token_url().get()),
            ..McpOAuthConfig::default()
        });
    }
    sends_sign_in_unencrypted(&server)
}

pub(crate) fn parse_kv_lines(raw: &str, default_sep: char) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let pair = trimmed.split_once(default_sep).or_else(|| {
            if default_sep == ':' {
                trimmed.split_once('=')
            } else {
                trimmed.split_once(':')
            }
        });
        if let Some((k, v)) = pair {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map
}

/// Parses an optional amount in US dollars into cents.
pub fn parse_cost_limit_cents(raw: &str) -> Result<Option<u64>, InvalidTokenLimit> {
    let trimmed = raw.trim().trim_start_matches('$').trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<f64>()
        .ok()
        .map(|usd| usd * 100.0)
        .filter(|cents| (1.0..=100_000_000.0).contains(cents))
        .map(|cents| Some(cents.round() as u64))
        .ok_or(InvalidTokenLimit)
}
