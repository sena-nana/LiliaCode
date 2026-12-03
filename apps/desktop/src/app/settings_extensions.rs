use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use lilia_harness::{
    AutomationRunRecord, AutomationSpec, DEFAULT_HOOK_TIMEOUT_MS, HarnessError, HookEvent,
    HookMatcherKind, HookRule, HookScope, LiliaMode, LiliaProfileSpec, LiliaProviderProfile,
    McpConfigScope, McpServerConfig, McpTransportConfig, MemoryRecord, MemoryScope, MemorySource,
    MigrationRunRecord, NamedCustomProfile, ProviderConnectionTestResult, RemoteBridgeServer,
    RemoteControlStatus, RuntimeIntrospection, SaveAutomationInput, SaveMemoryInput,
    ScaffoldPluginRequest, UserPluginKind, WebSearchConfig, WebSearchProviderKind,
    default_credential_key_for_provider, test_provider_connection,
};
use lilia_platform::tray::{SystemTrayConfig, SystemTrayHandle, TrayEvent};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;
use nana_ui_platform::host::WindowCommand;

use crate::composer::skill_rows_from_descriptors;
use crate::store::{
    AutomationItemRow, AutomationRunRow, ContextProviderRow, CustomProfileRow, HookRuleRow,
    McpServerRow, MemoryItemRow, MigrationRunRow, RemoteDeviceRow, RuntimeScopeRow, RuntimeToolRow,
    SettingsSection, UserPluginRow, WebSearchSettingsState, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, context_provider_rows_from_introspection,
    detected_env_rows_from_harness, provider_rows_from_profiles, remote_device_rows_from_status,
    runtime_scope_rows_from_introspection, runtime_tool_rows_from_introspection,
    user_plugin_rows_from_summaries,
};
use crate::view::DesktopMessage;

use super::{AUTOMATION_TICK_INTERVAL, DesktopError, LiliaDesktopApp};

impl LiliaDesktopApp {
    pub fn save_provider_profile(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let id = store.draft_provider_id().get_untracked();
        let trimmed_id = id.trim().to_owned();
        let protocol_family = store.draft_protocol_family().get_untracked();
        let endpoint = store.draft_endpoint().get_untracked();
        let model = store.draft_model().get_untracked();
        let mut credential_key = store
            .draft_credential_key()
            .get_untracked()
            .trim()
            .to_owned();
        let api_key = store.draft_api_key().get_untracked();
        let trimmed_api_key = api_key.trim();
        let editing_id = store.editing_provider_id().get_untracked();
        if credential_key.is_empty()
            && !editing_id.trim().is_empty()
            && let Ok(existing) = self.harness.list_provider_profiles()
            && let Some(found) = existing.into_iter().find(|p| p.id == editing_id.trim())
        {
            credential_key = found.credential_key;
        }
        if credential_key.is_empty() && !trimmed_api_key.is_empty() {
            credential_key = default_credential_key_for_provider(&trimmed_id);
        }
        let is_default = store.draft_provider_is_default().get_untracked();

        let profile = LiliaProviderProfile {
            id: trimmed_id.clone(),
            label: trimmed_id.clone(),
            protocol_family,
            endpoint,
            model,
            credential_key,
            is_default,
        };
        let _saved = self.harness.save_provider_profile_with_secret(
            profile,
            (!trimmed_api_key.is_empty()).then_some(trimmed_api_key),
        )?;

        store.draft_api_key().set(String::new());
        store.editing_provider_id().set(String::new());
        store.draft_provider_id().set(String::new());
        store.draft_protocol_family().set(String::new());
        store.draft_endpoint().set(String::new());
        store.draft_model().set(String::new());
        store.draft_credential_key().set(String::new());
        store.provider_test_status().set(String::new());
        self.sync_providers(store)?;

        store
            .status_text()
            .set(format!("Saved provider profile `{trimmed_id}`"));
        self.show_toast(store, "success", format!("已保存模型服务 `{trimmed_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_provider_profile(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let profiles = self.harness.list_provider_profiles()?;
        let Some(profile) = profiles.into_iter().find(|p| p.id == provider_id) else {
            return Ok(());
        };
        store.editing_provider_id().set(profile.id.clone());
        store.draft_provider_id().set(profile.id);
        store.draft_protocol_family().set(profile.protocol_family);
        store.draft_endpoint().set(profile.endpoint);
        store.draft_model().set(profile.model);
        store.draft_credential_key().set(profile.credential_key);
        store.draft_api_key().set(String::new());
        store.draft_provider_is_default().set(profile.is_default);
        store.provider_test_status().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn reset_provider_form(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.editing_provider_id().set(String::new());
        store.draft_provider_id().set(String::new());
        store.draft_protocol_family().set(String::new());
        store.draft_endpoint().set(String::new());
        store.draft_model().set(String::new());
        store.draft_credential_key().set(String::new());
        store.draft_api_key().set(String::new());
        store.provider_test_status().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_provider_profile(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let _ = self.harness.delete_provider_profile(provider_id)?;
        if store.editing_provider_id().get_untracked() == provider_id {
            store.editing_provider_id().set(String::new());
            store.draft_api_key().set(String::new());
        }
        self.sync_providers(store)?;
        store
            .status_text()
            .set(format!("Deleted provider `{provider_id}`"));
        self.show_toast(store, "info", format!("已删除模型服务 `{provider_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn set_default_provider(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let _ = self.harness.set_default_provider_profile(provider_id)?;
        self.sync_providers(store)?;
        store.status_text().set(format!(
            "Switched default model provider to `{provider_id}`"
        ));
        self.show_toast(
            store,
            "success",
            format!("已切换默认模型服务 `{provider_id}`"),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn import_env_provider(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        env_var: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let _ = self.harness.import_env_provider(env_var)?;
        self.sync_providers(store)?;
        store.status_text().set(format!(
            "Imported API credential from {env_var} to Keychain"
        ));
        self.show_toast(store, "success", format!("已从 {env_var} 导入凭据到钥匙串"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn refresh_runtime(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let introspection = self.harness.inspect_runtime()?;
        Self::apply_runtime_introspection(store, &introspection);
        store.status_text().set(format!(
            "运行环境已刷新 · {} · {} 个工具 · {} 个扩展",
            crate::store::mode_label_zh(&introspection.active_mode),
            introspection.registered_tools.len(),
            introspection.user_plugins.len()
        ));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn scaffold_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let plugin_id = store.draft_plugin_id().get_untracked();
        let name = store.draft_plugin_name().get_untracked();
        let description = store.draft_plugin_description().get_untracked();
        let kind = if store.draft_plugin_kind().get_untracked() == "rust_crate" {
            UserPluginKind::RustCrate
        } else {
            UserPluginKind::Process
        };

        let request = ScaffoldPluginRequest::new(plugin_id.trim(), name.trim(), description.trim())
            .with_kind(kind);
        let result = self.harness.scaffold_user_plugin(request)?;

        store.draft_plugin_id().set(String::new());
        store.draft_plugin_name().set(String::new());
        store.draft_plugin_description().set(String::new());

        self.sync_runtime_introspection(store)?;
        store.status_text().set(format!(
            "已创建扩展 `{}`（共 {} 个文件）",
            result.plugin_id,
            result.files_created.len()
        ));
        self.show_toast(
            store,
            "success",
            format!("已创建扩展 `{}`", result.plugin_id),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn validate_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        plugin_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let report = self.harness.validate_user_plugin(plugin_id)?;
        self.sync_runtime_introspection(store)?;

        let status = if report.valid {
            format!(
                "扩展 `{}` 校验通过（{} 项检查）",
                report.plugin_id,
                report.checks.len()
            )
        } else {
            format!(
                "扩展 `{}` 校验失败：{}",
                report.plugin_id,
                report.errors.join("；")
            )
        };
        store.status_text().set(status);
        self.show_toast(
            store,
            if report.valid { "success" } else { "warning" },
            if report.valid {
                format!("扩展 `{}` 校验通过", report.plugin_id)
            } else {
                format!("扩展 `{}` 校验未通过", report.plugin_id)
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn reload_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        plugin_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let receipt = self
            .harness
            .reload_user_plugin_live(plugin_id, &lilia_harness::ReloadOptions::default())?;
        self.sync_runtime_introspection(store)?;

        store.status_text().set(format!(
            "已热重载扩展 `{}`（版本第 {} 次）",
            receipt.plugin_id, receipt.generation,
        ));
        self.show_toast(
            store,
            "success",
            format!("已重载扩展 `{}`", receipt.plugin_id),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_toggle_host(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current = self.harness.remote_status()?;
        let next_enabled = !current.host_enabled;
        if next_enabled && self.remote_bridge.is_none() {
            self.remote_bridge = Some(self.harness.start_lan_remote_bridge()?);
        }
        let status = self.harness.remote_set_host_enabled(next_enabled)?;
        if !next_enabled {
            self.remote_bridge.take();
        }
        if let Some(tray) = &self.tray_handle {
            let _ = tray.set_remote_host_enabled(next_enabled);
        }
        Self::apply_remote_status(store, &status);
        store.status_text().set(if next_enabled {
            String::from("远程控制服务已启用")
        } else {
            String::from("远程控制服务已停用")
        });
        self.show_toast(
            store,
            "info",
            if next_enabled {
                "已启用远程控制"
            } else {
                "已停用远程控制"
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_start_pairing(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current = self.harness.remote_status()?;
        if current.host_enabled && self.remote_bridge.is_none() {
            self.remote_bridge = Some(self.harness.start_lan_remote_bridge()?);
        }
        let bridge_url = self
            .remote_bridge
            .as_ref()
            .map(RemoteBridgeServer::bridge_url)
            .unwrap_or_else(|| String::from("http://127.0.0.1:41478"));
        self.harness.remote_start_pairing(&bridge_url)?;
        self.sync_remote(store)?;
        store.status_text().set(String::from("已开启远程设备配对"));
        self.show_toast(store, "info", "已开启远程配对");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_cancel_pairing(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let status = self.harness.remote_cancel_pairing()?;
        Self::apply_remote_status(store, &status);
        store.status_text().set(String::from("已取消远程设备配对"));
        self.show_toast(store, "info", "已取消远程配对");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_revoke_device(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        device_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let status = self.harness.remote_revoke_device(device_id)?;
        Self::apply_remote_status(store, &status);
        store
            .status_text()
            .set(format!("已撤销远程设备 `{device_id}`"));
        self.show_toast(store, "info", format!("已撤销设备 `{device_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn select_settings_section(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        section: SettingsSection,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.active_tab().get_untracked() != WorkbenchTab::Settings {
            store.active_tab().set(WorkbenchTab::Settings);
        }
        if store.active_settings_section().get_untracked() != section {
            store.active_settings_section().set(section);
        }
        if !store.activity_focus_id().get_untracked().is_empty() {
            store.activity_focus_id().set(String::new());
        }
        self.sync_providers(store)?;
        self.sync_remote(store)?;
        self.sync_web_search(store);
        self.sync_custom_profiles(store);
        self.sync_m10_settings_data(store);
        if matches!(
            section,
            SettingsSection::Mcp
                | SettingsSection::Skills
                | SettingsSection::Hooks
                | SettingsSection::Extensions
                | SettingsSection::Telemetry
        ) {
            self.sync_runtime_introspection(store)?;
            self.sync_extensions_config(store)?;
        }
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn apply_provider_preset(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        preset: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let (id, protocol, endpoint, model) = match preset {
            "openai" => (
                "openai-main",
                "openai.chat-completions",
                "https://api.openai.com/v1",
                "gpt-4o-mini",
            ),
            "anthropic" => (
                "anthropic-main",
                "anthropic.messages",
                "https://api.anthropic.com/v1",
                "claude-sonnet-4-20250514",
            ),
            "deepseek" => (
                "deepseek-main",
                "openai.chat-completions",
                "https://api.deepseek.com/v1",
                "deepseek-chat",
            ),
            "ollama" => (
                "ollama-local",
                "openai.chat-completions",
                "http://127.0.0.1:11434/v1",
                "qwen2.5-coder:7b",
            ),
            _ => ("custom-provider", "openai.chat-completions", "", ""),
        };
        store.editing_provider_id().set(String::new());
        store.draft_provider_id().set(id.to_owned());
        store.draft_protocol_family().set(protocol.to_owned());
        store.draft_endpoint().set(endpoint.to_owned());
        store.draft_model().set(model.to_owned());
        store.draft_credential_key().set(String::new());
        store.draft_api_key().set(String::new());
        store.provider_test_status().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_providers(&self, store: Store<WorkbenchStore>) -> Result<(), DesktopError> {
        let providers = self.harness.list_provider_profiles()?;
        let rows = provider_rows_from_profiles(&providers);
        if store.providers().get_untracked() != rows {
            store.providers().set(rows);
        }
        let env_rows = detected_env_rows_from_harness(&self.harness.detect_env_providers());
        if store.detected_env_providers().get_untracked() != env_rows {
            store.detected_env_providers().set(env_rows);
        }
        let provider_ready = self.harness.has_registered_provider();
        if store.provider_ready().get_untracked() != provider_ready {
            store.provider_ready().set(provider_ready);
        }
        Ok(())
    }

    pub(super) fn sync_remote(&self, store: Store<WorkbenchStore>) -> Result<(), DesktopError> {
        let status = self.harness.remote_status()?;
        Self::apply_remote_status(store, &status);
        Ok(())
    }

    fn apply_remote_status(store: Store<WorkbenchStore>, status: &RemoteControlStatus) {
        if store.remote_host_enabled().get_untracked() != status.host_enabled {
            store.remote_host_enabled().set(status.host_enabled);
        }
        if store.remote_state_label().get_untracked() != status.state {
            store.remote_state_label().set(status.state.clone());
        }
        if store.remote_pc_name().get_untracked() != status.pc_name {
            store.remote_pc_name().set(status.pc_name.clone());
        }
        let pairing_uri = status
            .active_pairing
            .as_ref()
            .map(|pairing| pairing.pairing_uri.clone())
            .unwrap_or_default();
        if store.remote_pairing_uri().get_untracked() != pairing_uri {
            store.remote_pairing_uri().set(pairing_uri);
        }
        let devices: Vec<RemoteDeviceRow> = remote_device_rows_from_status(status);
        if store.remote_devices().get_untracked() != devices {
            store.remote_devices().set(devices);
        }
    }

    pub(super) fn load_mcp_server_rows(&self) -> Vec<McpServerRow> {
        let Ok(configs) = self.harness.list_mcp_server_configs() else {
            return Vec::new();
        };
        configs
            .into_iter()
            .map(|cfg| {
                let scope = match cfg.scope {
                    McpConfigScope::Global => "global",
                    McpConfigScope::Project => "project",
                };
                match cfg.transport {
                    McpTransportConfig::Stdio { command, args, .. } => {
                        let args_text = args.join(" ");
                        let target_summary = if args_text.is_empty() {
                            command.clone()
                        } else {
                            format!("{command} {args_text}")
                        };
                        McpServerRow {
                            name: cfg.name,
                            transport: String::from("stdio"),
                            command,
                            args_text,
                            url: String::new(),
                            target_summary,
                            enabled: cfg.enabled,
                            requires_approval: cfg.requires_approval,
                            scope: scope.to_owned(),
                            has_auth_token: false,
                        }
                    }
                    McpTransportConfig::Http {
                        url,
                        auth_credential_key,
                        ..
                    } => McpServerRow {
                        name: cfg.name,
                        transport: String::from("http"),
                        command: String::new(),
                        args_text: String::new(),
                        target_summary: url.clone(),
                        url,
                        enabled: cfg.enabled,
                        requires_approval: cfg.requires_approval,
                        scope: scope.to_owned(),
                        has_auth_token: auth_credential_key
                            .as_deref()
                            .is_some_and(|key| self.harness.has_mcp_auth_token(key)),
                    },
                }
            })
            .collect()
    }

    pub(super) fn load_hook_rule_rows(&self) -> Vec<HookRuleRow> {
        let Ok(rules) = self.harness.list_hooks() else {
            return Vec::new();
        };
        rules
            .into_iter()
            .map(|rule| HookRuleRow {
                id: rule.id,
                event: rule.event.as_str().to_owned(),
                matcher: rule.matcher.unwrap_or_else(|| String::from("*")),
                command: rule.command,
                args_text: rule.args.join(" "),
                enabled: rule.enabled,
                scope: match rule.scope {
                    HookScope::Global => String::from("global"),
                    HookScope::Project => String::from("project"),
                },
            })
            .collect()
    }

    pub(super) fn load_web_search_settings_state(&self) -> WebSearchSettingsState {
        let cfg = self.harness.load_web_search_config().unwrap_or_default();
        let has_api_key = self.harness.has_web_search_api_key(&cfg);
        WebSearchSettingsState {
            provider: cfg.provider.as_str().to_owned(),
            endpoint_override: cfg.endpoint_override.unwrap_or_default(),
            max_results: cfg.max_results,
            has_api_key,
        }
    }

    pub(super) fn sync_extensions_config(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let workspace = self.active_workspace_root(store)?;
        self.harness.set_active_workspace_root(workspace);
        let mcp_servers = self.load_mcp_server_rows();
        if store.mcp_servers().get_untracked() != mcp_servers {
            store.mcp_servers().set(mcp_servers);
        }
        let hooks = self.load_hook_rule_rows();
        if store.hook_rules().get_untracked() != hooks {
            store.hook_rules().set(hooks);
        }
        let skills = self
            .harness
            .list_skills()
            .map(|list| skill_rows_from_descriptors(&list))
            .unwrap_or_default();
        if store.discovered_skills().get_untracked() != skills {
            store.discovered_skills().set(skills);
        }
        Ok(())
    }

    pub(super) fn sync_web_search(&self, store: Store<WorkbenchStore>) {
        let cfg = self.load_web_search_settings_state();
        if store.web_search_provider().get_untracked() != cfg.provider {
            store.web_search_provider().set(cfg.provider);
        }
        if store.web_search_endpoint().get_untracked() != cfg.endpoint_override {
            store.web_search_endpoint().set(cfg.endpoint_override);
        }
        let max_str = cfg.max_results.to_string();
        if store.web_search_max_results().get_untracked() != max_str {
            store.web_search_max_results().set(max_str);
        }
        if store.web_search_has_key().get_untracked() != cfg.has_api_key {
            store.web_search_has_key().set(cfg.has_api_key);
        }
    }

    pub fn save_mcp_server(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let name = store.draft_mcp_name().get_untracked();
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入 MCP 服务器名称",
            ))));
        }
        let transport = store.draft_mcp_transport().get_untracked();
        let command = store.draft_mcp_command().get_untracked();
        let args_text = store.draft_mcp_args().get_untracked();
        let url = store.draft_mcp_url().get_untracked();
        let token = store.draft_mcp_auth_token().get_untracked();
        let requires_approval = store.draft_mcp_requires_approval().get_untracked();

        let existing = self
            .harness
            .list_mcp_server_configs()
            .ok()
            .and_then(|list| {
                list.into_iter()
                    .find(|s| s.scope == McpConfigScope::Global && s.name == trimmed_name)
            });

        let mut cfg = if transport.eq_ignore_ascii_case("http") {
            let mut base = McpServerConfig::http(trimmed_name, url.trim());
            if let (
                McpTransportConfig::Http {
                    auth_credential_key,
                    headers,
                    auth_header,
                    auth_scheme,
                    ..
                },
                Some(McpTransportConfig::Http {
                    auth_credential_key: prev_key,
                    headers: prev_h,
                    auth_header: prev_ah,
                    auth_scheme: prev_as,
                    ..
                }),
            ) = (&mut base.transport, existing.as_ref().map(|e| &e.transport))
            {
                *auth_credential_key = prev_key.clone();
                *headers = prev_h.clone();
                *auth_header = prev_ah.clone();
                *auth_scheme = prev_as.clone();
            }
            base
        } else {
            let args: Vec<String> = args_text.split_whitespace().map(str::to_owned).collect();
            let mut base = McpServerConfig::stdio(trimmed_name, command.trim(), args);
            if let (
                McpTransportConfig::Stdio { env, cwd, .. },
                Some(McpTransportConfig::Stdio {
                    env: prev_env,
                    cwd: prev_cwd,
                    ..
                }),
            ) = (&mut base.transport, existing.as_ref().map(|e| &e.transport))
            {
                *env = prev_env.clone();
                *cwd = prev_cwd.clone();
            }
            base
        };
        cfg.enabled = true;
        cfg.requires_approval = requires_approval;
        cfg.scope = McpConfigScope::Global;

        let _status = self.harness.upsert_mcp_server_with_auth(
            McpConfigScope::Global,
            cfg,
            (!token.trim().is_empty()).then_some(token.as_str()),
        )?;

        store.draft_mcp_name().set(String::new());
        store.draft_mcp_command().set(String::new());
        store.draft_mcp_args().set(String::new());
        store.draft_mcp_url().set(String::new());
        store.draft_mcp_auth_token().set(String::new());
        self.sync_extensions_config(store)?;
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(
            store,
            "success",
            format!("已保存并同步 MCP 服务 `{trimmed_name}`"),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_mcp_server(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(found) = store
            .mcp_servers()
            .get_untracked()
            .into_iter()
            .find(|row| row.name == name)
        {
            store.draft_mcp_name().set(found.name);
            store.draft_mcp_transport().set(found.transport);
            store.draft_mcp_command().set(found.command);
            store.draft_mcp_args().set(found.args_text);
            store.draft_mcp_url().set(found.url);
            store.draft_mcp_auth_token().set(String::new());
            store
                .draft_mcp_requires_approval()
                .set(found.requires_approval);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn toggle_mcp_server(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
        scope: &str,
        enabled: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let workspace = self.active_workspace_root(store)?;
        self.harness.set_active_workspace_root(workspace);
        self.harness
            .set_mcp_server_enabled(parse_mcp_scope(scope), name, enabled)?;
        self.sync_extensions_config(store)?;
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(
            store,
            "info",
            if enabled {
                format!("已启用 MCP 服务 `{name}`")
            } else {
                format!("已停用 MCP 服务 `{name}`")
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_mcp_server(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
        scope: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let workspace = self.active_workspace_root(store)?;
        self.harness.set_active_workspace_root(workspace);
        self.harness
            .remove_mcp_server(parse_mcp_scope(scope), name)?;
        self.sync_extensions_config(store)?;
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(store, "info", format!("已删除 MCP 服务 `{name}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn save_hook_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let id = store.draft_hook_id().get_untracked();
        let event = store.draft_hook_event().get_untracked();
        let matcher = store.draft_hook_matcher().get_untracked();
        let command = store.draft_hook_command().get_untracked();
        let args_text = store.draft_hook_args().get_untracked();

        let event_enum = match event.trim() {
            "PreToolUse" | "pre_tool_use" => HookEvent::PreToolUse,
            "PostToolUse" | "post_tool_use" => HookEvent::PostToolUse,
            "SessionStart" | "session_start" => HookEvent::SessionStart,
            "TurnEnd" | "turn_end" => HookEvent::TurnEnd,
            _ => {
                return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                    "不支持的 Hook 生命周期事件",
                ))));
            }
        };
        let matcher_opt = {
            let m = matcher.trim();
            (!m.is_empty()).then(|| m.to_owned())
        };
        let args: Vec<String> = args_text.split_whitespace().map(str::to_owned).collect();
        let rule = HookRule {
            id: id.trim().to_owned(),
            event: event_enum,
            matcher: matcher_opt,
            matcher_kind: HookMatcherKind::Glob,
            command: command.trim().to_owned(),
            args,
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
            enabled: true,
            env: BTreeMap::new(),
            cwd: None,
            scope: HookScope::Global,
        };
        self.harness.upsert_hook(HookScope::Global, rule)?;

        store.draft_hook_id().set(String::new());
        store.draft_hook_command().set(String::new());
        store.draft_hook_args().set(String::new());
        self.sync_extensions_config(store)?;
        self.show_toast(
            store,
            "success",
            format!("已保存 Hook 规则 `{}`", id.trim()),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_hook_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
        scope: &str,
        enabled: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let workspace = self.active_workspace_root(store)?;
        self.harness.set_active_workspace_root(workspace);
        self.harness
            .set_hook_enabled(parse_hook_scope(scope), id, enabled)?;
        self.sync_extensions_config(store)?;
        self.show_toast(
            store,
            "info",
            if enabled {
                format!("已启用 Hook 规则 `{id}`")
            } else {
                format!("已停用 Hook 规则 `{id}`")
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_hook_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
        scope: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let workspace = self.active_workspace_root(store)?;
        self.harness.set_active_workspace_root(workspace);
        self.harness.remove_hook(parse_hook_scope(scope), id)?;
        self.sync_extensions_config(store)?;
        self.show_toast(store, "info", format!("已删除 Hook 规则 `{id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn create_global_skill_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let name = store.draft_skill_name().get_untracked();
        let desc = store.draft_skill_description().get_untracked();
        let body = store.draft_skill_body().get_untracked();

        self.harness.create_global_skill(&name, &desc, &body)?;

        store.draft_skill_name().set(String::new());
        store.draft_skill_description().set(String::new());
        store.draft_skill_body().set(String::new());
        self.sync_extensions_config(store)?;
        self.show_toast(
            store,
            "success",
            format!("已创建全局技能 `/{}`", name.trim()),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_global_skill_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness.delete_global_skill(name)?;
        self.sync_extensions_config(store)?;
        self.show_toast(store, "info", format!("已删除全局技能 `/{name}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn use_skill_in_composer(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.draft_prompt().set(format!("/{name} "));
        store.composer_popup_dismissed().set(true);
        self.select_tab(window_id, cx, WorkbenchTab::Conversation)?;
        Ok(())
    }

    pub fn save_web_search_config_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let provider_raw = store.web_search_provider().get_untracked();
        let endpoint = store.web_search_endpoint().get_untracked();
        let max_results_raw = store.web_search_max_results().get_untracked();
        let api_key = store.web_search_api_key().get_untracked();

        let provider_kind = WebSearchProviderKind::from_str_id(&provider_raw).ok_or_else(|| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "不支持的搜索提供方: {provider_raw}"
            )))
        })?;
        let max_results = max_results_raw
            .trim()
            .parse::<usize>()
            .unwrap_or(5)
            .clamp(1, 20);
        let endpoint_override = {
            let trimmed = endpoint.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let cfg = WebSearchConfig {
            provider: provider_kind,
            credential_key: None,
            endpoint_override,
            max_results,
            timeout_ms: WebSearchConfig::default().timeout_ms,
        };

        let saved = self.harness.save_web_search_config(
            cfg,
            (!api_key.trim().is_empty()).then_some(api_key.as_str()),
        )?;
        let has_key = self.harness.has_web_search_api_key(&saved);

        store.web_search_api_key().set(String::new());
        store
            .web_search_provider()
            .set(saved.provider.as_str().to_owned());
        store
            .web_search_endpoint()
            .set(saved.endpoint_override.unwrap_or_default());
        store
            .web_search_max_results()
            .set(saved.max_results.to_string());
        store.web_search_has_key().set(has_key);
        self.show_toast(store, "success", "已保存联网搜索配置并热更新引擎");
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_runtime_introspection(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let introspection = self.harness.inspect_runtime()?;
        Self::apply_runtime_introspection(store, &introspection);
        Ok(())
    }

    fn apply_runtime_introspection(
        store: Store<WorkbenchStore>,
        introspection: &RuntimeIntrospection,
    ) {
        if store.runtime_active_mode().get_untracked() != introspection.active_mode {
            store
                .runtime_active_mode()
                .set(introspection.active_mode.clone());
        }
        let scopes: Vec<RuntimeScopeRow> = runtime_scope_rows_from_introspection(introspection);
        if store.runtime_scopes().get_untracked() != scopes {
            store.runtime_scopes().set(scopes);
        }
        let tools: Vec<RuntimeToolRow> = runtime_tool_rows_from_introspection(introspection);
        if store.runtime_tools().get_untracked() != tools {
            store.runtime_tools().set(tools);
        }
        let context_providers: Vec<ContextProviderRow> =
            context_provider_rows_from_introspection(introspection);
        if store.runtime_context_providers().get_untracked() != context_providers {
            store.runtime_context_providers().set(context_providers);
        }
        let user_plugins: Vec<UserPluginRow> =
            user_plugin_rows_from_summaries(&introspection.user_plugins);
        if store.user_plugins().get_untracked() != user_plugins {
            store.user_plugins().set(user_plugins);
        }
    }

    pub(super) fn start_test_provider_connection(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        target_id: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let (profile, secret_override, label) = if let Some(id) = target_id {
            let profiles = self.harness.list_provider_profiles()?;
            let Some(found) = profiles.into_iter().find(|p| p.id == id) else {
                return Err(DesktopError::Harness(HarnessError::Agent(format!(
                    "provider `{id}` was not found"
                ))));
            };
            let label = found.label.clone();
            (found, None, label)
        } else {
            let id = store.draft_provider_id().get_untracked().trim().to_owned();
            let protocol_family = store
                .draft_protocol_family()
                .get_untracked()
                .trim()
                .to_owned();
            let endpoint = store.draft_endpoint().get_untracked().trim().to_owned();
            let model = store.draft_model().get_untracked().trim().to_owned();
            let mut credential_key = store
                .draft_credential_key()
                .get_untracked()
                .trim()
                .to_owned();
            let editing_id = store.editing_provider_id().get_untracked();
            if credential_key.is_empty()
                && !editing_id.trim().is_empty()
                && let Ok(existing) = self.harness.list_provider_profiles()
                && let Some(found) = existing.into_iter().find(|p| p.id == editing_id.trim())
            {
                credential_key = found.credential_key;
            }
            let api_key = store.draft_api_key().get_untracked();
            let secret_override = (!api_key.trim().is_empty()).then(|| api_key.trim().to_owned());
            let label = if id.is_empty() {
                String::from("当前配置")
            } else {
                id.clone()
            };
            let profile = LiliaProviderProfile {
                id: if id.is_empty() {
                    String::from("draft")
                } else {
                    id
                },
                label: label.clone(),
                protocol_family: if protocol_family.is_empty() {
                    String::from("openai.chat-completions")
                } else {
                    protocol_family
                },
                endpoint,
                model: if model.is_empty() {
                    String::from("default")
                } else {
                    model
                },
                credential_key,
                is_default: false,
            };
            (profile, secret_override, label)
        };

        store.provider_testing().set(true);
        store
            .provider_test_status()
            .set(format!("正在测试 `{label}` 连接..."));
        cx.flush_reactive()?;

        let dispatch_ctx = context.clone();
        std::thread::spawn(move || {
            let result = match test_provider_connection(&profile, secret_override.as_deref()) {
                Ok(res) => res,
                Err(err) => ProviderConnectionTestResult {
                    ok: false,
                    latency_ms: 0,
                    status_code: None,
                    message: err.to_string(),
                },
            };
            dispatch_ctx.dispatch(DesktopMessage::ProviderConnectionTested { label, result });
        });
        Ok(())
    }

    pub(super) fn handle_provider_connection_tested(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        label: &str,
        result: ProviderConnectionTestResult,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.provider_testing().set(false);
        let summary = format!("{label}: {}", result.message);
        store.provider_test_status().set(summary.clone());
        store.status_text().set(summary.clone());
        self.show_toast(
            store,
            if result.ok { "success" } else { "warning" },
            summary,
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_m10_settings_data(&self, store: Store<WorkbenchStore>) {
        if let Ok(memories) = self.harness.list_memories(None, None) {
            let rows: Vec<MemoryItemRow> = memories.iter().map(memory_row_from_record).collect();
            if store.memories().get_untracked() != rows {
                store.memories().set(rows);
            }
        }
        if let Ok(automations) = self.harness.list_automations() {
            let rows: Vec<AutomationItemRow> =
                automations.iter().map(automation_row_from_spec).collect();
            if store.automations().get_untracked() != rows {
                store.automations().set(rows);
            }
        }
        if let Ok(runs) = self.harness.list_automation_runs(None) {
            let rows: Vec<AutomationRunRow> =
                runs.iter().map(automation_run_row_from_record).collect();
            if store.automation_runs().get_untracked() != rows {
                store.automation_runs().set(rows);
            }
        }
        if let Ok(migrations) = self.harness.list_migration_runs() {
            let rows: Vec<MigrationRunRow> = migrations
                .iter()
                .map(migration_run_row_from_record)
                .collect();
            if store.migration_runs().get_untracked() != rows {
                store.migration_runs().set(rows);
            }
        }
    }

    pub fn save_memory_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let title = store.draft_memory_title().get_untracked();
        let content = store.draft_memory_content().get_untracked();
        let scope_str = store.draft_memory_scope().get_untracked();
        let tags: Vec<String> = store
            .draft_memory_tags()
            .get_untracked()
            .split([',', '，'])
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
        let scope = MemoryScope::parse(&scope_str);
        let project_id = if scope == MemoryScope::Project {
            let pid = store.active_project_id().get_untracked();
            (!pid.is_empty()).then_some(pid)
        } else {
            None
        };
        let editing_id = store.draft_editing_memory_id().get_untracked();
        let is_editing = !editing_id.trim().is_empty();
        let saved = self.harness.save_memory(SaveMemoryInput {
            id: is_editing.then_some(editing_id),
            scope,
            project_id,
            task_id: None,
            title: title.trim().to_owned(),
            content: content.trim().to_owned(),
            tags,
            source: MemorySource::Manual,
        })?;
        store.draft_editing_memory_id().set(String::new());
        store.draft_memory_title().set(String::new());
        store.draft_memory_content().set(String::new());
        store.draft_memory_tags().set(String::new());
        self.sync_m10_settings_data(store);
        if let Ok(domain) = self.harness.domain_summary() {
            Self::apply_domain_summary(store, &domain);
        }
        self.show_toast(
            store,
            "success",
            format!(
                "{}：{}",
                if is_editing {
                    "已更新记忆"
                } else {
                    "已保存记忆"
                },
                saved.title
            ),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_memory_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(row) = store
            .memories()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == id)
        {
            store.draft_editing_memory_id().set(row.id);
            store.draft_memory_scope().set(row.scope);
            store.draft_memory_title().set(row.title);
            store.draft_memory_content().set(row.content);
            store.draft_memory_tags().set(row.tags_text);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn cancel_edit_memory_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.draft_editing_memory_id().set(String::new());
        store.draft_memory_scope().set(String::from("global"));
        store.draft_memory_title().set(String::new());
        store.draft_memory_content().set(String::new());
        store.draft_memory_tags().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_memory_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness.delete_memory(id)?;
        if store.draft_editing_memory_id().get_untracked() == id {
            store.draft_editing_memory_id().set(String::new());
            store.draft_memory_title().set(String::new());
            store.draft_memory_content().set(String::new());
            store.draft_memory_tags().set(String::new());
        }
        self.sync_m10_settings_data(store);
        if let Ok(domain) = self.harness.domain_summary() {
            Self::apply_domain_summary(store, &domain);
        }
        self.show_toast(store, "info", "已删除记忆");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn save_automation_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let name = store.draft_automation_name().get_untracked();
        let prompt = store.draft_automation_prompt().get_untracked();
        let interval_secs = store
            .draft_automation_interval_secs()
            .get_untracked()
            .trim()
            .parse::<u64>()
            .unwrap_or(3600)
            .max(60);
        let pid = store.active_project_id().get_untracked();
        let editing_id = store.draft_editing_automation_id().get_untracked();
        let is_editing = !editing_id.trim().is_empty();
        let saved = self.harness.save_automation(SaveAutomationInput {
            id: is_editing.then_some(editing_id),
            name: name.trim().to_owned(),
            prompt: prompt.trim().to_owned(),
            interval_secs,
            project_id: (!pid.is_empty()).then_some(pid),
            task_id: None,
            enabled: true,
        })?;
        store.draft_editing_automation_id().set(String::new());
        store.draft_automation_name().set(String::new());
        store.draft_automation_prompt().set(String::new());
        store
            .draft_automation_interval_secs()
            .set(String::from("3600"));
        self.sync_m10_settings_data(store);
        self.refresh_automation_scheduler();
        if let Ok(domain) = self.harness.domain_summary() {
            Self::apply_domain_summary(store, &domain);
        }
        self.show_toast(
            store,
            "success",
            format!(
                "{}：{}",
                if is_editing {
                    "已更新定时任务"
                } else {
                    "已创建定时任务"
                },
                saved.name
            ),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_automation_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(row) = store
            .automations()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == id)
        {
            store.draft_editing_automation_id().set(row.id);
            store.draft_automation_name().set(row.name);
            store.draft_automation_prompt().set(row.prompt);
            store
                .draft_automation_interval_secs()
                .set(row.interval_secs.to_string());
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn cancel_edit_automation_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.draft_editing_automation_id().set(String::new());
        store.draft_automation_name().set(String::new());
        store.draft_automation_prompt().set(String::new());
        store
            .draft_automation_interval_secs()
            .set(String::from("3600"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_automation_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
        enabled: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness.toggle_automation(id, enabled)?;
        self.sync_m10_settings_data(store);
        self.refresh_automation_scheduler();
        self.show_toast(
            store,
            "info",
            if enabled {
                "已启用定时任务"
            } else {
                "已暂停定时任务"
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn run_automation_now_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(ctx) = context {
            let turn_executor = self.harness.turn_executor();
            let dispatch_ctx = ctx.clone();
            let target_id = id.to_owned();
            std::thread::spawn(move || match turn_executor.run_automation_now(&target_id) {
                Ok(record) => {
                    let error = record.error.clone();
                    dispatch_ctx.dispatch(DesktopMessage::AutomationTickCompleted {
                        runs: vec![record],
                        error,
                    });
                }
                Err(err) => {
                    dispatch_ctx.dispatch(DesktopMessage::AutomationTickCompleted {
                        runs: Vec::new(),
                        error: Some(err.to_string()),
                    });
                }
            });
            self.show_toast(store, "info", "正在后台执行定时任务...");
            cx.flush_reactive()?;
            return Ok(());
        }
        let record = self.harness.run_automation_now(id)?;
        self.sync_m10_settings_data(store);
        let msg = if let Some(err) = record.error {
            format!("定时任务执行失败：{err}")
        } else {
            format!("定时任务已运行：{}", record.summary)
        };
        self.show_toast(store, "info", msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_automation_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness.delete_automation(id)?;
        if store.draft_editing_automation_id().get_untracked() == id {
            store.draft_editing_automation_id().set(String::new());
            store.draft_automation_name().set(String::new());
            store.draft_automation_prompt().set(String::new());
            store
                .draft_automation_interval_secs()
                .set(String::from("3600"));
        }
        self.sync_m10_settings_data(store);
        self.refresh_automation_scheduler();
        if let Ok(domain) = self.harness.domain_summary() {
            Self::apply_domain_summary(store, &domain);
        }
        self.show_toast(store, "info", "已删除定时任务");
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn refresh_automation_scheduler(&mut self) {
        let has_enabled = self
            .harness
            .list_automations()
            .ok()
            .is_some_and(|list| list.iter().any(|spec| spec.enabled));
        if has_enabled {
            if self.automation_tick_at.is_none() {
                self.automation_tick_at = Some(Instant::now() + AUTOMATION_TICK_INTERVAL);
            }
        } else {
            self.automation_tick_at = None;
        }
    }

    pub fn trigger_periodic_automation_tick(
        &mut self,
        now: Instant,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> bool {
        let automations = self.harness.list_automations().unwrap_or_default();
        let enabled: Vec<&AutomationSpec> = automations.iter().filter(|a| a.enabled).collect();
        if enabled.is_empty() {
            self.automation_tick_at = None;
            return false;
        }
        self.automation_tick_at = Some(now + AUTOMATION_TICK_INTERVAL);

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let has_due = enabled
            .into_iter()
            .any(|spec| spec.next_run_at_ms.is_none_or(|due| due <= now_ms));
        if !has_due {
            return false;
        }
        if self.automation_tick_in_flight.swap(true, Ordering::AcqRel) {
            return false;
        }

        let turn_executor = self.harness.turn_executor();
        let in_flight = Arc::clone(&self.automation_tick_in_flight);
        let dispatch_ctx = context.cloned();

        std::thread::spawn(move || {
            let outcome = turn_executor.tick_due_automations();
            in_flight.store(false, Ordering::Release);
            if let Some(ctx) = dispatch_ctx {
                match outcome {
                    Ok(runs) => {
                        ctx.dispatch(DesktopMessage::AutomationTickCompleted { runs, error: None });
                    }
                    Err(err) => {
                        ctx.dispatch(DesktopMessage::AutomationTickCompleted {
                            runs: Vec::new(),
                            error: Some(err.to_string()),
                        });
                    }
                }
            }
        });
        true
    }

    pub fn handle_automation_tick_completed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        runs: Vec<AutomationRunRecord>,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        self.refresh_automation_scheduler();
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.sync_m10_settings_data(store);
        if let Ok(domain) = self.harness.domain_summary() {
            Self::apply_domain_summary(store, &domain);
        }
        if let Some(err) = error {
            self.show_toast(store, "warning", format!("定时自动化检查失败：{err}"));
        } else if !runs.is_empty() {
            self.show_toast(
                store,
                "info",
                format!("定时自动化已自动执行 {} 项任务", runs.len()),
            );
        }
        cx.flush_reactive()?;
        Ok(())
    }

    // === Custom Profiles ===

    pub(super) fn sync_custom_profiles(&self, store: Store<WorkbenchStore>) {
        let active_profile_id = self.harness.active_profile_spec().profile_id.clone();
        let active_name = active_profile_id
            .strip_prefix("lilia.profile.custom.")
            .unwrap_or_default()
            .to_owned();
        if store.active_profile_name().get_untracked() != active_name {
            store.active_profile_name().set(active_name);
        }
        let rows: Vec<CustomProfileRow> = self
            .harness
            .list_custom_profiles()
            .map(|list| {
                list.iter()
                    .map(|p| custom_profile_row_from_named(p, &active_profile_id))
                    .collect()
            })
            .unwrap_or_default();
        if store.custom_profiles().get_untracked() != rows {
            store.custom_profiles().set(rows);
        }
    }

    pub fn save_custom_profile_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let name = store.draft_profile_name().get_untracked();
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Profile(String::from(
                "请输入自定义配置名称",
            ))));
        }
        let base_mode = match store
            .draft_profile_base_mode()
            .get_untracked()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "minimal" => LiliaMode::Minimal,
            "code" => LiliaMode::Code,
            "creator" => LiliaMode::Creator,
            _ => LiliaMode::Standard,
        };
        let model_override = store.draft_profile_model_id().get_untracked();
        let instructions_raw = store.draft_profile_instructions().get_untracked();

        let mut spec = LiliaProfileSpec::default_for_mode(base_mode);
        if !model_override.trim().is_empty() {
            spec.model_id = model_override.trim().to_owned();
        }
        let custom_lines: Vec<String> = instructions_raw
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        if !custom_lines.is_empty() {
            spec.system_instructions = custom_lines;
        }
        self.harness.save_custom_profile(trimmed_name, &spec)?;

        store.draft_profile_name().set(String::new());
        store.draft_profile_model_id().set(String::new());
        store.draft_profile_instructions().set(String::new());
        self.sync_custom_profiles(store);
        self.show_toast(
            store,
            "success",
            format!("已保存自定义配置 `{trimmed_name}`"),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_custom_profile_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let spec = self.harness.load_custom_profile(name)?;
        store.draft_profile_name().set(name.to_owned());
        store
            .draft_profile_base_mode()
            .set(spec.mode.as_str().to_owned());
        store.draft_profile_model_id().set(spec.model_id);
        store
            .draft_profile_instructions()
            .set(spec.system_instructions.join("\n"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn activate_custom_profile_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let spec = self.harness.activate_custom_profile(name)?;
        store.active_mode().set(spec.mode.as_str().to_owned());
        self.sync_custom_profiles(store);
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(store, "success", format!("已启用自定义配置 `{name}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_custom_profile_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness.delete_custom_profile(name)?;
        self.sync_custom_profiles(store);
        self.show_toast(store, "info", format!("已删除自定义配置 `{name}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn pick_legacy_db_file(
        &mut self,
        context: &RuntimeProgramContext<DesktopMessage>,
    ) -> Result<(), DesktopError> {
        let dispatch_ctx = context.clone();
        std::thread::spawn(move || {
            let picked = lilia_platform::dialog::pick(lilia_platform::FileDialogRequest {
                title: Some(String::from("选择旧版 Lilia 数据库 (lilia.db)")),
                filters: vec![lilia_platform::FileFilter {
                    name: String::from("SQLite 数据库"),
                    extensions: vec![
                        String::from("db"),
                        String::from("sqlite"),
                        String::from("sqlite3"),
                    ],
                }],
                ..Default::default()
            });
            if let Some(path) = picked.into_iter().next() {
                dispatch_ctx.dispatch(DesktopMessage::LegacyDbPicked(
                    path.to_string_lossy().into_owned(),
                ));
            }
        });
        Ok(())
    }

    pub fn preview_legacy_import_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let path = store.draft_legacy_db_path().get_untracked();
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先输入或选择旧数据库路径",
            ))));
        }
        let preview = self.harness.preview_legacy_import(trimmed)?;
        let summary = format!(
            "检测到：{} 个项目 · {} 个任务 · {} 个会话 · {} 条消息 · {} 条记忆 · {} 个自动化",
            preview.counts.projects,
            preview.counts.tasks,
            preview.counts.conversations,
            preview.counts.messages,
            preview.counts.memories,
            preview.counts.automations
        );
        let warnings = preview.warnings.join("；");
        store.legacy_preview_ready().set(true);
        store.legacy_preview_summary().set(summary);
        store.legacy_preview_warnings().set(warnings);
        self.show_toast(store, "info", "预览完成，请确认后执行导入");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn execute_legacy_import_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let path = store.draft_legacy_db_path().get_untracked();
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let report = self.harness.execute_legacy_import(trimmed)?;
        store.legacy_preview_ready().set(false);
        let msg = format!(
            "导入完成：新增 {} 个项目、{} 个任务、{} 条记忆、{} 个自动化",
            report.imported.projects,
            report.imported.tasks,
            report.imported.memories,
            report.imported.automations
        );
        self.sync_store_from_harness(store, None, None, Some(msg.clone()))?;
        self.sync_m10_settings_data(store);
        self.show_toast(store, "success", msg);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn start_system_tray(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        headless_fallback: bool,
    ) {
        if self.tray_handle.is_some() {
            return;
        }
        let remote = self.harness.remote_status().ok();
        let keep_awake_enabled = remote.as_ref().is_some_and(|r| r.keep_awake_enabled);
        let remote_host_enabled = remote.as_ref().is_some_and(|r| r.host_enabled);
        let cfg = SystemTrayConfig {
            tooltip: String::from("LiliaCode"),
            keep_awake_enabled,
            remote_host_enabled,
            headless_fallback,
        };
        let dispatch_ctx = context.cloned();
        if let Ok(handle) = SystemTrayHandle::start(cfg, move |ev| {
            if let Some(ctx) = &dispatch_ctx {
                ctx.dispatch(DesktopMessage::TrayEventReceived(ev));
            }
        }) {
            let status = handle.status();
            self.tray_handle = Some(handle);
            if status.keep_awake_enabled && self.keep_awake_guard.is_none() {
                self.keep_awake_guard = lilia_platform::power::KeepAwakeGuard::acquire().ok();
            }
            if let Some(session) = self.windows.get(&window_id) {
                session.store.tray_active().set(true);
                session
                    .store
                    .tray_keep_awake()
                    .set(status.keep_awake_enabled);
            }
        }
    }

    pub fn handle_tray_event(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        event: TrayEvent,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        match event {
            TrayEvent::ShowWindow => Ok(vec![
                WindowCommand::SetSkipTaskbar {
                    id: window_id,
                    skip_taskbar: false,
                },
                WindowCommand::SetMinimized {
                    id: window_id,
                    minimized: false,
                },
                WindowCommand::Focus(window_id),
            ]),
            TrayEvent::HideWindow => Ok(vec![
                WindowCommand::SetMinimized {
                    id: window_id,
                    minimized: true,
                },
                WindowCommand::SetSkipTaskbar {
                    id: window_id,
                    skip_taskbar: true,
                },
            ]),
            TrayEvent::ToggleKeepAwake => {
                let current = self
                    .harness
                    .remote_status()
                    .map(|r| r.keep_awake_enabled)
                    .unwrap_or(false);
                let next = !current;
                let _ = self.harness.remote_set_keep_awake_enabled(next);
                if next {
                    if self.keep_awake_guard.is_none() {
                        self.keep_awake_guard =
                            lilia_platform::power::KeepAwakeGuard::acquire().ok();
                    }
                } else {
                    self.keep_awake_guard.take();
                }
                if let Some(tray) = &self.tray_handle {
                    let _ = tray.set_keep_awake_checked(next);
                }
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    store.tray_keep_awake().set(next);
                    self.show_toast(
                        store,
                        "info",
                        if next {
                            "已开启系统防休眠"
                        } else {
                            "已关闭系统防休眠"
                        },
                    );
                    cx.flush_reactive()?;
                }
                Ok(Vec::new())
            }
            TrayEvent::Quit => {
                self.flush_window_state();
                self.keep_awake_guard.take();
                if let Some(tray) = self.tray_handle.take() {
                    tray.shutdown();
                }
                Ok(vec![WindowCommand::Close(window_id)])
            }
        }
    }
}

fn format_relative_ms(ms: u64) -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if ms == 0 || now_ms < ms {
        return String::from("已运行");
    }
    let elapsed_secs = (now_ms - ms) / 1000;
    if elapsed_secs < 60 {
        String::from("刚刚运行")
    } else if elapsed_secs < 3600 {
        format!("{} 分钟前运行", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("{} 小时前运行", elapsed_secs / 3600)
    } else {
        format!("{} 天前运行", elapsed_secs / 86_400)
    }
}

pub(super) fn memory_row_from_record(rec: &MemoryRecord) -> MemoryItemRow {
    MemoryItemRow {
        id: rec.id.clone(),
        scope: rec.scope.as_str().to_owned(),
        title: rec.title.clone(),
        content: rec.content.clone(),
        tags_text: rec.tags.join(", "),
        source: rec.source.as_str().to_owned(),
    }
}

pub(super) fn automation_row_from_spec(spec: &AutomationSpec) -> AutomationItemRow {
    let last_run_label = spec
        .last_run_at_ms
        .map(format_relative_ms)
        .unwrap_or_default();
    AutomationItemRow {
        id: spec.id.clone(),
        name: spec.name.clone(),
        prompt: spec.prompt.clone(),
        interval_secs: spec.interval_secs,
        enabled: spec.enabled,
        last_run_label,
    }
}

pub(super) fn automation_run_row_from_record(run: &AutomationRunRecord) -> AutomationRunRow {
    let status = match run.status {
        lilia_harness::ProductWorkflowRunStatus::Running => String::from("运行中"),
        lilia_harness::ProductWorkflowRunStatus::Completed => String::from("已完成"),
        lilia_harness::ProductWorkflowRunStatus::Failed => String::from("失败"),
        lilia_harness::ProductWorkflowRunStatus::Cancelled => String::from("已取消"),
        lilia_harness::ProductWorkflowRunStatus::Queued => String::from("排队中"),
        lilia_harness::ProductWorkflowRunStatus::Waiting => String::from("等待中"),
    };
    AutomationRunRow {
        run_id: run.run_id.clone(),
        automation_id: run.automation_id.clone(),
        status,
        summary: run.summary.clone(),
        error: run.error.clone().unwrap_or_default(),
    }
}

pub(super) fn migration_run_row_from_record(run: &MigrationRunRecord) -> MigrationRunRow {
    let summary = format!(
        "导入 {} 项目 / {} 任务 / {} 记忆 / {} 自动化",
        run.counts.projects, run.counts.tasks, run.counts.memories, run.counts.automations
    );
    MigrationRunRow {
        run_id: run.run_id.clone(),
        source_path: run.source_path.clone(),
        status: run.status.clone(),
        summary,
        error: run.error_summary.clone().unwrap_or_default(),
    }
}

pub(super) fn custom_profile_row_from_named(
    profile: &NamedCustomProfile,
    active_profile_id: &str,
) -> CustomProfileRow {
    let instruction_preview = profile
        .spec
        .system_instructions
        .first()
        .cloned()
        .unwrap_or_default();
    CustomProfileRow {
        name: profile.name.clone(),
        base_mode: profile.spec.mode.as_str().to_owned(),
        model_id: profile.spec.model_id.clone(),
        instruction_preview,
        is_active: profile.spec.profile_id == active_profile_id,
    }
}

fn parse_mcp_scope(scope: &str) -> McpConfigScope {
    if scope.eq_ignore_ascii_case("project") {
        McpConfigScope::Project
    } else {
        McpConfigScope::Global
    }
}

fn parse_hook_scope(scope: &str) -> HookScope {
    if scope.eq_ignore_ascii_case("project") {
        HookScope::Project
    } else {
        HookScope::Global
    }
}
