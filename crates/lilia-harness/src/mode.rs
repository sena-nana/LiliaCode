use mutsuki_agent_contracts::{
    AgentContextPolicy, AgentError, AgentPermissionMode, AgentPermissionPolicy,
    AgentPersistenceDistributionPolicy, AgentProfilePlugin, AgentProtocolAdapterSelection,
    AgentProviderInstance, AgentRuntimeMode, AgentRuntimePolicy, AgentRuntimeProfile,
    ApprovalDenialPolicy, ContextCachePolicy, ToolSideEffect,
};
use mutsuki_agent_services::AgentRuntimeProfileBuilder;
use serde::{Deserialize, Serialize};

use crate::ask_user::ASK_USER_TOOL_NAME;
use crate::permission_mode::{LiliaPermissionMode, glob_matches};
use crate::context_cache::{ContextSegment, ContextSegmentTier, LiliaContextPrefixOrder};
use crate::memory_service::{
    MEMORY_CONTEXT_PROVIDER_ID, MEMORY_DELETE_TOOL_NAME, MEMORY_SAVE_TOOL_NAME,
    MEMORY_SEARCH_TOOL_NAME, MEMORY_TOOLS_PLUGIN_ID, MEMORY_UPDATE_TOOL_NAME,
};
use crate::plan_mode::{PLAN_MODE_SYSTEM_RULE, SUBMIT_PLAN_TOOL_NAME, plan_profile_id_for};
use crate::subagent::{
    SUBAGENT_CANCEL_TOOL_NAME, SUBAGENT_LIST_TOOL_NAME, SUBAGENT_PLUGIN_ID,
    SUBAGENT_SPAWN_TOOL_NAME,
};
use lilia_plugin_creator::USER_PLUGINS_HOST_PLUGIN_ID;
use lilia_plugin_extensions::{SKILL_LOAD_TOOL_NAME, SKILLS_CONTEXT_PROVIDER_ID, SKILLS_PLUGIN_ID};
use lilia_plugin_mcp::{
    PLUGIN_ID as MCP_PLUGIN_ID, TOOL_GET_PROMPT, TOOL_LIST_PROMPTS, TOOL_LIST_RESOURCES,
    TOOL_READ_RESOURCE,
};
use lilia_plugin_web::{PLUGIN_ID as WEB_PLUGIN_ID, WEB_FETCH_TOOL_NAME, WEB_SEARCH_TOOL_NAME};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_allowlist: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permission_mode: Option<LiliaPermissionMode>,
}

impl LiliaProfileSpec {
    pub fn default_for_mode(mode: LiliaMode) -> Self {
        // Order context providers from most static -> most dynamic so prompt prefix caching
        // keeps SystemPersona + StaticWorkspaceRules + workspace/skills/plugins byte-stable
        // ahead of per-turn volatile providers (memory, git/LSP coding state, browser state).
        let context_providers = match mode {
            LiliaMode::Minimal => Vec::new(),
            LiliaMode::Standard => vec![
                "lilia.context.workspace".to_owned(),
                SKILLS_CONTEXT_PROVIDER_ID.to_owned(),
                MEMORY_CONTEXT_PROVIDER_ID.to_owned(),
                "lilia.context.browser".to_owned(),
            ],
            LiliaMode::Code => vec![
                "lilia.context.workspace".to_owned(),
                SKILLS_CONTEXT_PROVIDER_ID.to_owned(),
                MEMORY_CONTEXT_PROVIDER_ID.to_owned(),
                "lilia.context.coding".to_owned(),
                "lilia.context.browser".to_owned(),
            ],
            LiliaMode::Creator => vec![
                "lilia.context.workspace".to_owned(),
                SKILLS_CONTEXT_PROVIDER_ID.to_owned(),
                "lilia.context.plugins".to_owned(),
                MEMORY_CONTEXT_PROVIDER_ID.to_owned(),
                "lilia.context.coding".to_owned(),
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
            tool_allowlist: None,
            max_steps: None,
            default_permission_mode: None,
        }
    }

    /// Builds the cache-stable [`LiliaContextPrefixOrder`] for this profile (optionally in
    /// read-only Plan Mode), ordering system persona segments, static rules, and enabled tool IDs.
    pub fn build_context_prefix_order(&self, plan_mode: bool) -> LiliaContextPrefixOrder {
        self.build_context_prefix_order_with_mcp(plan_mode, &[])
    }

    pub fn build_context_prefix_order_with_mcp(
        &self,
        plan_mode: bool,
        mcp_tools: &[String],
    ) -> LiliaContextPrefixOrder {
        self.build_context_prefix_order_with_dynamic_tools(plan_mode, mcp_tools, &[])
    }

    pub fn build_context_prefix_order_with_dynamic_tools(
        &self,
        plan_mode: bool,
        mcp_tools: &[String],
        user_plugin_tools: &[String],
    ) -> LiliaContextPrefixOrder {
        self.build_context_prefix_order_inner(plan_mode, false, mcp_tools, user_plugin_tools)
    }

    fn build_context_prefix_order_inner(
        &self,
        plan_mode: bool,
        include_dynamic_in_plan: bool,
        mcp_tools: &[String],
        user_plugin_tools: &[String],
    ) -> LiliaContextPrefixOrder {
        let mut prefix_order = LiliaContextPrefixOrder::new();
        for (idx, instruction) in self.system_instructions.iter().enumerate() {
            prefix_order.push_segment(ContextSegment::new(
                format!("persona.{idx:03}"),
                ContextSegmentTier::SystemPersona,
                instruction.clone(),
            ));
        }
        if plan_mode {
            prefix_order.push_segment(ContextSegment::new(
                "rules.plan_mode",
                ContextSegmentTier::StaticWorkspaceRules,
                PLAN_MODE_SYSTEM_RULE,
            ));
        }
        for plugin in self.profile_plugins_inner(
            plan_mode,
            include_dynamic_in_plan,
            mcp_tools,
            user_plugin_tools,
        ) {
            for tool_id in &plugin.tools {
                prefix_order.register_tool_id(tool_id);
            }
        }
        prefix_order
    }

    pub fn compile_agent_profile(&self) -> Result<AgentRuntimeProfile, AgentError> {
        self.compile_agent_profile_with_dynamic_tools(false, &[], &[])
    }

    /// Compiles the read-only Plan Mode counterpart profile (`<profile_id>.plan`) restricting
    /// mutating tools while exposing read-only inspection plus `ask_user` and `submit_plan`.
    pub fn compile_plan_agent_profile(&self) -> Result<AgentRuntimeProfile, AgentError> {
        self.compile_agent_profile_with_dynamic_tools(true, &[], &[])
    }

    /// Compiles the read-only Plan Mode profile including explicitly filtered read-only
    /// dynamic MCP and user-plugin tools.
    pub fn compile_agent_profile_with_plan_readonly_tools(
        &self,
        readonly_mcp_tools: &[String],
        readonly_user_plugin_tools: &[String],
    ) -> Result<AgentRuntimeProfile, AgentError> {
        self.compile_agent_profile_inner(true, true, readonly_mcp_tools, readonly_user_plugin_tools)
    }

    /// Compiles this profile including dynamically discovered MCP tools (`mcp.<server>.<tool>`)
    /// whenever the mode's `enable_mcp` capability is true and `plan_mode` is false.
    pub fn compile_agent_profile_with_mcp(
        &self,
        plan_mode: bool,
        mcp_tools: &[String],
    ) -> Result<AgentRuntimeProfile, AgentError> {
        self.compile_agent_profile_with_dynamic_tools(plan_mode, mcp_tools, &[])
    }

    /// Compiles this profile including dynamically discovered MCP tools and live-reloaded
    /// Creator user plugin tools (`plugin.<plugin_id>.<tool>`).
    pub fn compile_agent_profile_with_dynamic_tools(
        &self,
        plan_mode: bool,
        mcp_tools: &[String],
        user_plugin_tools: &[String],
    ) -> Result<AgentRuntimeProfile, AgentError> {
        self.compile_agent_profile_inner(plan_mode, false, mcp_tools, user_plugin_tools)
    }

    fn compile_agent_profile_inner(
        &self,
        plan_mode: bool,
        include_dynamic_in_plan: bool,
        mcp_tools: &[String],
        user_plugin_tools: &[String],
    ) -> Result<AgentRuntimeProfile, AgentError> {
        let profile_id = if plan_mode {
            plan_profile_id_for(&self.profile_id)
        } else {
            self.profile_id.clone()
        };
        let cache_key_prefix = if plan_mode {
            Some(format!("lilia:{}:plan", self.mode.as_str()))
        } else {
            Some(format!("lilia:{}", self.mode.as_str()))
        };
        let prefix_order = self.build_context_prefix_order_inner(
            plan_mode,
            include_dynamic_in_plan,
            mcp_tools,
            user_plugin_tools,
        );

        let mut builder = AgentRuntimeProfileBuilder::new(&profile_id)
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
                    cache_key_prefix,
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
            .approval_denial_policy(ApprovalDenialPolicy::ContinueWithToolError)
            .persistence_distribution(AgentPersistenceDistributionPolicy {
                durable_sessions: true,
                session_store_service: Some("lilia.service.session_store".to_owned()),
                database_service: Some("lilia.service.database".to_owned()),
                distributed_service: None,
                remote_adapters: false,
                remote_subagents: false,
            });

        for instruction in prefix_order.ordered_system_instructions() {
            builder = builder.system_instruction(instruction);
        }

        for plugin in self.profile_plugins_inner(
            plan_mode,
            include_dynamic_in_plan,
            mcp_tools,
            user_plugin_tools,
        ) {
            builder = builder.plugin(plugin);
        }

        builder.build()
    }

    fn profile_plugins_inner(
        &self,
        plan_mode: bool,
        include_dynamic_in_plan: bool,
        mcp_tools: &[String],
        user_plugin_tools: &[String],
    ) -> Vec<AgentProfilePlugin> {
        let caps = self.mode.capabilities();
        let mut plugins = Vec::new();

        let workspace_tools = match (self.mode, plan_mode) {
            (LiliaMode::Minimal, _) => vec![
                "workspace.list_dir".to_owned(),
                "workspace.read_file".to_owned(),
            ],
            (_, true) => vec![
                "workspace.glob".to_owned(),
                "workspace.list_dir".to_owned(),
                "workspace.read_file".to_owned(),
                "workspace.search_text".to_owned(),
            ],
            (_, false) => vec![
                "workspace.create_dir".to_owned(),
                "workspace.delete_file".to_owned(),
                "workspace.edit_file".to_owned(),
                "workspace.glob".to_owned(),
                "workspace.list_dir".to_owned(),
                "workspace.read_file".to_owned(),
                "workspace.rename_path".to_owned(),
                "workspace.search_text".to_owned(),
                "workspace.write_file".to_owned(),
            ],
        };
        plugins.push(AgentProfilePlugin {
            plugin_id: "lilia.plugin.workspace".to_owned(),
            generation: 1,
            tools: sort_tool_ids(workspace_tools),
            services: vec!["lilia.service.workspace".to_owned()],
        });

        if caps.enable_coding {
            let coding_tools = if plan_mode {
                vec![
                    "coding.code_index".to_owned(),
                    "coding.git_diff".to_owned(),
                    "coding.git_status".to_owned(),
                    "coding.git_worktree_list".to_owned(),
                    "coding.lsp_definition".to_owned(),
                    "coding.lsp_diagnostics".to_owned(),
                    "coding.lsp_hover".to_owned(),
                    "coding.lsp_references".to_owned(),
                ]
            } else {
                vec![
                    "coding.apply_patch".to_owned(),
                    "coding.code_index".to_owned(),
                    "coding.git_diff".to_owned(),
                    "coding.git_status".to_owned(),
                    "coding.git_worktree_list".to_owned(),
                    "coding.lsp_definition".to_owned(),
                    "coding.lsp_diagnostics".to_owned(),
                    "coding.lsp_hover".to_owned(),
                    "coding.lsp_references".to_owned(),
                ]
            };
            plugins.push(AgentProfilePlugin {
                plugin_id: "lilia.plugin.coding".to_owned(),
                generation: 1,
                tools: sort_tool_ids(coding_tools),
                services: vec!["lilia.service.coding".to_owned()],
            });
        } else if self.mode == LiliaMode::Standard {
            let mut standard_git_tools = vec![
                "coding.git_diff".to_owned(),
                "coding.git_status".to_owned(),
                "coding.git_worktree_list".to_owned(),
            ];
            if !plan_mode {
                standard_git_tools.push("coding.apply_patch".to_owned());
            }
            plugins.push(AgentProfilePlugin {
                plugin_id: "lilia.plugin.coding".to_owned(),
                generation: 1,
                tools: sort_tool_ids(standard_git_tools),
                services: vec!["lilia.service.coding".to_owned()],
            });
        }
        if !plan_mode && self.mode != LiliaMode::Minimal {
            plugins.push(AgentProfilePlugin {
                plugin_id: "lilia.plugin.terminal".to_owned(),
                generation: 1,
                tools: vec!["terminal.exec".to_owned()],
                services: vec!["lilia.service.terminal".to_owned()],
            });
        }
        if !plan_mode && caps.enable_ptc {
            plugins.push(AgentProfilePlugin {
                plugin_id: "lilia.plugin.ptc".to_owned(),
                generation: 1,
                tools: vec![
                    "run_tool_program".to_owned(),
                    "ptc.read_artifact".to_owned(),
                ],
                services: vec!["lilia.service.ptc".to_owned()],
            });
        }
        if caps.enable_creator {
            let creator_tools = if plan_mode {
                vec![
                    "creator.inspect_runtime".to_owned(),
                    "creator.validate_plugin".to_owned(),
                ]
            } else {
                vec![
                    "creator.delete_plugin".to_owned(),
                    "creator.inspect_runtime".to_owned(),
                    "creator.reload_plan".to_owned(),
                    "creator.scaffold_plugin".to_owned(),
                    "creator.unload_plugin".to_owned(),
                    "creator.validate_plugin".to_owned(),
                ]
            };
            plugins.push(AgentProfilePlugin {
                plugin_id: "lilia.plugin.creator".to_owned(),
                generation: 1,
                tools: sort_tool_ids(creator_tools),
                services: vec!["lilia.service.creator".to_owned()],
            });
        }
        if caps.enable_browser {
            let browser_tools = if plan_mode {
                vec!["browser.observe".to_owned()]
            } else {
                vec![
                    "browser.act".to_owned(),
                    "browser.navigate".to_owned(),
                    "browser.observe".to_owned(),
                ]
            };
            plugins.push(AgentProfilePlugin {
                plugin_id: "lilia.plugin.browser".to_owned(),
                generation: 1,
                tools: sort_tool_ids(browser_tools),
                services: vec!["lilia.service.browser".to_owned()],
            });
        }
        if caps.enable_web_search {
            plugins.push(AgentProfilePlugin {
                plugin_id: WEB_PLUGIN_ID.to_owned(),
                generation: 1,
                tools: sort_tool_ids(vec![
                    WEB_FETCH_TOOL_NAME.to_owned(),
                    WEB_SEARCH_TOOL_NAME.to_owned(),
                ]),
                services: vec!["lilia.service.web".to_owned()],
            });
        }
        if caps.enable_mcp {
            let mut effective_mcp_tools = vec![
                TOOL_LIST_RESOURCES.to_owned(),
                TOOL_LIST_PROMPTS.to_owned(),
                TOOL_READ_RESOURCE.to_owned(),
                TOOL_GET_PROMPT.to_owned(),
            ];
            if !plan_mode || include_dynamic_in_plan {
                effective_mcp_tools.extend(mcp_tools.iter().cloned());
            }
            plugins.push(AgentProfilePlugin {
                plugin_id: MCP_PLUGIN_ID.to_owned(),
                generation: 1,
                tools: sort_tool_ids(effective_mcp_tools),
                services: vec!["lilia.service.mcp".to_owned()],
            });
        }
        if (!plan_mode || include_dynamic_in_plan)
            && self.mode != LiliaMode::Minimal
            && !user_plugin_tools.is_empty()
        {
            plugins.push(AgentProfilePlugin {
                plugin_id: USER_PLUGINS_HOST_PLUGIN_ID.to_owned(),
                generation: 1,
                tools: sort_tool_ids(user_plugin_tools.to_vec()),
                services: vec!["lilia.service.user_plugins".to_owned()],
            });
        }
        if self.mode != LiliaMode::Minimal {
            let memory_tools = if plan_mode {
                vec![MEMORY_SEARCH_TOOL_NAME.to_owned()]
            } else {
                vec![
                    MEMORY_SAVE_TOOL_NAME.to_owned(),
                    MEMORY_SEARCH_TOOL_NAME.to_owned(),
                    MEMORY_UPDATE_TOOL_NAME.to_owned(),
                    MEMORY_DELETE_TOOL_NAME.to_owned(),
                ]
            };
            plugins.push(AgentProfilePlugin {
                plugin_id: MEMORY_TOOLS_PLUGIN_ID.to_owned(),
                generation: 1,
                tools: sort_tool_ids(memory_tools),
                services: vec!["lilia.service.memory".to_owned()],
            });
            plugins.push(AgentProfilePlugin {
                plugin_id: SKILLS_PLUGIN_ID.to_owned(),
                generation: 1,
                tools: vec![SKILL_LOAD_TOOL_NAME.to_owned()],
                services: Vec::new(),
            });
        }
        if plan_mode || self.mode != LiliaMode::Minimal {
            let mut interaction_tools = vec![ASK_USER_TOOL_NAME.to_owned()];
            if plan_mode {
                interaction_tools.push(SUBMIT_PLAN_TOOL_NAME.to_owned());
            }
            plugins.push(AgentProfilePlugin {
                plugin_id: "lilia.plugin.interaction".to_owned(),
                generation: 1,
                tools: sort_tool_ids(interaction_tools),
                services: Vec::new(),
            });
        }
        if caps.enable_subagents {
            plugins.push(AgentProfilePlugin {
                plugin_id: SUBAGENT_PLUGIN_ID.to_owned(),
                generation: 1,
                tools: sort_tool_ids(vec![
                    SUBAGENT_SPAWN_TOOL_NAME.to_owned(),
                    SUBAGENT_LIST_TOOL_NAME.to_owned(),
                    SUBAGENT_CANCEL_TOOL_NAME.to_owned(),
                ]),
                services: vec!["lilia.service.subagent".to_owned()],
            });
        }

        if let Some(allowlist) = self.tool_allowlist.as_ref() {
            let patterns: Vec<&str> = allowlist
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            plugins.retain_mut(|plugin| {
                plugin
                    .tools
                    .retain(|tool| patterns.iter().any(|pat| glob_matches(pat, tool)));
                !plugin.tools.is_empty()
            });
        }

        plugins
    }
}

fn sort_tool_ids(ids: Vec<String>) -> Vec<String> {
    let mut order = LiliaContextPrefixOrder::new();
    for id in ids {
        order.register_tool_id(id);
    }
    order.stable_tool_ids()
}
