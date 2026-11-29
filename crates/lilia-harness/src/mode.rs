use mutsuki_agent_contracts::{
    AgentContextPolicy, AgentError, AgentPermissionMode, AgentPermissionPolicy,
    AgentPersistenceDistributionPolicy, AgentProfilePlugin, AgentProtocolAdapterSelection,
    AgentProviderInstance, AgentRuntimeMode, AgentRuntimePolicy, AgentRuntimeProfile,
    ContextCachePolicy, ToolSideEffect,
};
use mutsuki_agent_services::AgentRuntimeProfileBuilder;
use serde::{Deserialize, Serialize};

/// DeepSeek-Harness-aligned operational presets for LiliaCode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiliaMode {
    #[default]
    Standard,
    Code,
    Minimal,
    Creator,
}

impl LiliaMode {
    pub const ALL: [Self; 4] = [Self::Standard, Self::Code, Self::Minimal, Self::Creator];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Code => "code",
            Self::Minimal => "minimal",
            Self::Creator => "creator",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Code => "Code + PTC",
            Self::Minimal => "Minimal",
            Self::Creator => "Creator",
        }
    }

    pub fn from_str_id(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "standard" => Some(Self::Standard),
            "code" => Some(Self::Code),
            "minimal" => Some(Self::Minimal),
            "creator" => Some(Self::Creator),
            _ => None,
        }
    }

    pub const fn capabilities(self) -> LiliaModeCapabilities {
        match self {
            Self::Standard => LiliaModeCapabilities {
                mode: Self::Standard,
                enable_coding: false,
                enable_ptc: false,
                enable_creator: false,
                enable_browser: true,
                enable_subagents: true,
                enable_mcp: true,
                enable_web_search: true,
                default_permission_mode: AgentPermissionMode::Ask,
            },
            Self::Code => LiliaModeCapabilities {
                mode: Self::Code,
                enable_coding: true,
                enable_ptc: true,
                enable_creator: false,
                enable_browser: true,
                enable_subagents: true,
                enable_mcp: true,
                enable_web_search: true,
                default_permission_mode: AgentPermissionMode::Ask,
            },
            Self::Minimal => LiliaModeCapabilities {
                mode: Self::Minimal,
                enable_coding: false,
                enable_ptc: false,
                enable_creator: false,
                enable_browser: false,
                enable_subagents: false,
                enable_mcp: false,
                enable_web_search: false,
                default_permission_mode: AgentPermissionMode::Ask,
            },
            Self::Creator => LiliaModeCapabilities {
                mode: Self::Creator,
                enable_coding: true,
                enable_ptc: true,
                enable_creator: true,
                enable_browser: true,
                enable_subagents: true,
                enable_mcp: true,
                enable_web_search: true,
                default_permission_mode: AgentPermissionMode::Ask,
            },
        }
    }
}

/// Capability matrix derived from a [`LiliaMode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiliaModeCapabilities {
    pub mode: LiliaMode,
    pub enable_coding: bool,
    pub enable_ptc: bool,
    pub enable_creator: bool,
    pub enable_browser: bool,
    pub enable_subagents: bool,
    pub enable_mcp: bool,
    pub enable_web_search: bool,
    pub default_permission_mode: AgentPermissionMode,
}

/// Serializable product profile specification compiled into a Mutsuki `AgentRuntimeProfile`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiliaProfileSpec {
    pub profile_id: String,
    pub mode: LiliaMode,
    pub runtime_mode: AgentRuntimeMode,
    pub protocol_family: String,
    pub adapter_id: String,
    pub provider_instance_id: String,
    pub model_id: String,
    pub system_instructions: Vec<String>,
    pub enabled_context_providers: Vec<String>,
}

impl LiliaProfileSpec {
    pub fn default_for_mode(mode: LiliaMode) -> Self {
        let context_providers = match mode {
            LiliaMode::Minimal => Vec::new(),
            LiliaMode::Standard => vec![
                "lilia.context.workspace".to_owned(),
                "lilia.context.browser".to_owned(),
            ],
            LiliaMode::Code => vec![
                "lilia.context.workspace".to_owned(),
                "lilia.context.coding".to_owned(),
                "lilia.context.browser".to_owned(),
            ],
            LiliaMode::Creator => vec![
                "lilia.context.workspace".to_owned(),
                "lilia.context.coding".to_owned(),
                "lilia.context.plugins".to_owned(),
                "lilia.context.browser".to_owned(),
            ],
        };
        Self {
            profile_id: format!("lilia.profile.{}", mode.as_str()),
            mode,
            runtime_mode: AgentRuntimeMode::Production,
            protocol_family: "openai.chat-completions".to_owned(),
            adapter_id: "mutsuki.adapter.openai".to_owned(),
            provider_instance_id: "lilia.provider.default".to_owned(),
            model_id: "deepseek-chat".to_owned(),
            system_instructions: vec![format!(
                "You are LiliaCode running in {} mode.",
                mode.label()
            )],
            enabled_context_providers: context_providers,
        }
    }

    pub fn compile_agent_profile(&self) -> Result<AgentRuntimeProfile, AgentError> {
        let caps = self.mode.capabilities();
        let mut builder = AgentRuntimeProfileBuilder::new(&self.profile_id)
            .mode(self.runtime_mode)
            .runtime_policy(AgentRuntimePolicy::default())
            .provider(AgentProviderInstance {
                instance_id: self.provider_instance_id.clone(),
                adapter_id: self.adapter_id.clone(),
                credential_ref: None,
                capability_tags: vec![self.mode.as_str().to_owned()],
                endpoint_profile: None,
                test_only: self.runtime_mode == AgentRuntimeMode::Test,
            })
            .adapter(AgentProtocolAdapterSelection {
                protocol_family: self.protocol_family.clone(),
                adapter_id: self.adapter_id.clone(),
                provider_instance_id: self.provider_instance_id.clone(),
                model: self.model_id.clone(),
                fallback_provider_instance_ids: Vec::new(),
            })
            .context_policy(AgentContextPolicy {
                provider_ids: self.enabled_context_providers.clone(),
                cache_policy: ContextCachePolicy {
                    cache_key_prefix: Some(format!("lilia:{}", self.mode.as_str())),
                    ..ContextCachePolicy::harness_default()
                },
                ..AgentContextPolicy::default()
            })
            .permission_policy(AgentPermissionPolicy {
                auto_allow: vec![ToolSideEffect::None, ToolSideEffect::WorkspaceRead],
                require_approval: vec![
                    ToolSideEffect::WorkspaceWrite,
                    ToolSideEffect::ExternalWrite,
                ],
                allowed_permissions: Vec::new(),
            })
            .persistence_distribution(AgentPersistenceDistributionPolicy {
                durable_sessions: true,
                session_store_service: Some("lilia.service.session_store".to_owned()),
                database_service: Some("lilia.service.database".to_owned()),
                distributed_service: None,
                remote_adapters: false,
                remote_subagents: false,
            });

        for instruction in &self.system_instructions {
            builder = builder.system_instruction(instruction.clone());
        }

        let workspace_tools = match self.mode {
            LiliaMode::Minimal => vec![
                "workspace.read_file".to_owned(),
                "workspace.list_dir".to_owned(),
            ],
            LiliaMode::Standard | LiliaMode::Code | LiliaMode::Creator => vec![
                "workspace.read_file".to_owned(),
                "workspace.list_dir".to_owned(),
                "workspace.search_text".to_owned(),
                "workspace.write_file".to_owned(),
            ],
        };
        builder = builder.plugin(AgentProfilePlugin {
            plugin_id: "lilia.plugin.workspace".to_owned(),
            generation: 1,
            tools: workspace_tools,
            services: vec!["lilia.service.workspace".to_owned()],
        });

        if caps.enable_coding {
            builder = builder.plugin(AgentProfilePlugin {
                plugin_id: "lilia.plugin.coding".to_owned(),
                generation: 1,
                tools: vec![
                    "coding.git_status".to_owned(),
                    "coding.git_diff".to_owned(),
                    "coding.git_worktree_list".to_owned(),
                    "coding.code_index".to_owned(),
                    "coding.apply_patch".to_owned(),
                ],
                services: vec!["lilia.service.coding".to_owned()],
            });
        }
        if self.mode != LiliaMode::Minimal {
            builder = builder.plugin(AgentProfilePlugin {
                plugin_id: "lilia.plugin.terminal".to_owned(),
                generation: 1,
                tools: vec!["terminal.exec".to_owned()],
                services: vec!["lilia.service.terminal".to_owned()],
            });
        }
        if caps.enable_ptc {
            builder = builder.plugin(AgentProfilePlugin {
                plugin_id: "lilia.plugin.ptc".to_owned(),
                generation: 1,
                tools: vec!["run_tool_program".to_owned()],
                services: vec!["lilia.service.ptc".to_owned()],
            });
        }
        if caps.enable_creator {
            builder = builder.plugin(AgentProfilePlugin {
                plugin_id: "lilia.plugin.creator".to_owned(),
                generation: 1,
                tools: vec![
                    "creator.inspect_runtime".to_owned(),
                    "creator.validate_plugin".to_owned(),
                    "creator.scaffold_plugin".to_owned(),
                    "creator.reload_plan".to_owned(),
                ],
                services: vec!["lilia.service.creator".to_owned()],
            });
        }
        if caps.enable_browser {
            builder = builder.plugin(AgentProfilePlugin {
                plugin_id: "lilia.plugin.browser".to_owned(),
                generation: 1,
                tools: vec![
                    "browser.observe".to_owned(),
                    "browser.navigate".to_owned(),
                    "browser.act".to_owned(),
                ],
                services: vec!["lilia.service.browser".to_owned()],
            });
        }

        builder.build()
    }
}
