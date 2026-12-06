use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use lilia_harness::{
    DEFAULT_HOOK_TIMEOUT_MS, HarnessError, HookEvent, HookMatcherKind, HookRule, HookScope,
    LiliaHarnessRuntime, McpConfigScope, McpServerConfig, McpTransportConfig,
    ScaffoldPluginRequest, SkillScope, UserPluginKind, WorkspaceSandbox,
};
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::{DesktopError, LiliaDesktopApp};
use crate::composer::skill_rows_from_descriptors;
use crate::messages::SettingsMsg;
use crate::store::{
    ConversationStoreStoreFields, HookRuleRow, McpServerRow, SettingsStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};

impl LiliaDesktopApp {
    pub fn scaffold_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let plugin_id = settings.draft_plugin_id().get_untracked();
        let name = settings.draft_plugin_name().get_untracked();
        let description = settings.draft_plugin_description().get_untracked();
        let kind = if settings.draft_plugin_kind().get_untracked() == "rust_crate" {
            UserPluginKind::RustCrate
        } else {
            UserPluginKind::Process
        };

        let request = ScaffoldPluginRequest::new(plugin_id.trim(), name.trim(), description.trim())
            .with_kind(kind);
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = guard.scaffold_user_plugin(request);
                let introspection = guard.inspect_runtime().ok();
                drop(guard);
                let msg = match outcome {
                    Ok(result) => SettingsMsg::PluginScaffoldCompleted {
                        toast_msg: format!("已创建扩展 `{}`", result.plugin_id),
                        introspection,
                        error: None,
                    },
                    Err(err) => SettingsMsg::PluginScaffoldCompleted {
                        toast_msg: String::new(),
                        introspection,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let result = self.harness_read().scaffold_user_plugin(request)?;

        settings.draft_plugin_id().set(String::new());
        settings.draft_plugin_name().set(String::new());
        settings.draft_plugin_description().set(String::new());
        settings.draft_plugin_kind().set(String::from("rust_crate"));

        self.sync_runtime_introspection(store)?;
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let plugin_id_owned = plugin_id.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = guard.validate_user_plugin(&plugin_id_owned);
                let introspection = guard.inspect_runtime().ok();
                drop(guard);
                let msg = match outcome {
                    Ok(report) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: if report.valid { "success" } else { "warning" },
                        toast_msg: if report.valid {
                            format!("扩展 `{}` 校验通过", report.plugin_id)
                        } else {
                            format!("扩展 `{}` 校验未通过", report.plugin_id)
                        },
                        introspection,
                        error: None,
                    },
                    Err(err) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "error",
                        toast_msg: String::new(),
                        introspection,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let report = self.harness_read().validate_user_plugin(plugin_id)?;
        self.sync_runtime_introspection(store)?;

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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let plugin_id_owned = plugin_id.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = guard.reload_user_plugin_live(
                    &plugin_id_owned,
                    &lilia_harness::ReloadOptions::default(),
                );
                let introspection = guard.inspect_runtime().ok();
                drop(guard);
                let msg = match outcome {
                    Ok(receipt) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "success",
                        toast_msg: format!("已重载扩展 `{}`", receipt.plugin_id),
                        introspection,
                        error: None,
                    },
                    Err(err) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "error",
                        toast_msg: String::new(),
                        introspection,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let receipt = self
            .harness_read()
            .reload_user_plugin_live(plugin_id, &lilia_harness::ReloadOptions::default())?;
        self.sync_runtime_introspection(store)?;

        self.show_toast(
            store,
            "success",
            format!("已重载扩展 `{}`", receipt.plugin_id),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn uninstall_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        plugin_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = plugin_id.trim();
        let valid_id = (2..=48).contains(&trimmed.len())
            && !trimmed.contains("..")
            && !trimmed.contains('/')
            && !trimmed.contains('\\')
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !valid_id {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "扩展标识不合法，无法卸载",
            ))));
        }

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let trimmed_owned = trimmed.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = uninstall_plugin_blocking(&guard, &trimmed_owned);
                let introspection = guard.inspect_runtime().ok();
                drop(guard);
                let msg = match outcome {
                    Ok(()) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "info",
                        toast_msg: format!("已卸载扩展 `{trimmed_owned}`"),
                        introspection,
                        error: None,
                    },
                    Err(err) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "error",
                        toast_msg: String::new(),
                        introspection,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }

        let guard = self.harness_read();
        uninstall_plugin_blocking(&guard, trimmed)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
        drop(guard);

        self.sync_runtime_introspection(store)?;
        self.show_toast(store, "info", format!("已卸载扩展 `{trimmed}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn unload_plugin_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        plugin_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = plugin_id.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .unload_user_plugin(&trimmed)
                    .map_err(|err| err.to_string());
                let introspection = guard.inspect_runtime().ok();
                drop(guard);
                let msg = match res {
                    Ok(receipt) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "info",
                        toast_msg: if receipt.removed_tools.is_empty() {
                            format!("已停用扩展 `{trimmed}`")
                        } else {
                            format!(
                                "已停用扩展 `{trimmed}`（移除 {} 个工具）",
                                receipt.removed_tools.len()
                            )
                        },
                        introspection,
                        error: None,
                    },
                    Err(err) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "error",
                        toast_msg: String::new(),
                        introspection,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let receipt = self.harness_read().unload_user_plugin(&trimmed)?;
        self.sync_runtime_introspection(store)?;
        let toast = if receipt.removed_tools.is_empty() {
            format!("已停用扩展 `{trimmed}`")
        } else {
            format!(
                "已停用扩展 `{trimmed}`（移除 {} 个工具）",
                receipt.removed_tools.len()
            )
        };
        self.show_toast(store, "info", toast);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_plugin_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        plugin_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = plugin_id.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .delete_user_plugin(&trimmed)
                    .map_err(|err| err.to_string());
                let introspection = guard.inspect_runtime().ok();
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "info",
                        toast_msg: format!("已删除扩展 `{trimmed}`"),
                        introspection,
                        error: None,
                    },
                    Err(err) => SettingsMsg::PluginOperationCompleted {
                        toast_tone: "error",
                        toast_msg: String::new(),
                        introspection,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        self.harness_read().delete_user_plugin(&trimmed)?;
        self.sync_runtime_introspection(store)?;
        self.show_toast(store, "info", format!("已删除扩展 `{trimmed}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn load_mcp_server_rows(&self) -> Vec<McpServerRow> {
        let guard = self.harness_read();
        collect_mcp_server_rows(&guard)
    }

    pub(in crate::app) fn load_hook_rule_rows(&self) -> Vec<HookRuleRow> {
        let Ok(rules) = self.harness_read().list_hooks() else {
            return Vec::new();
        };
        rules
            .into_iter()
            .map(|rule| HookRuleRow {
                id: rule.id,
                event: rule.event.as_str().to_owned(),
                matcher: rule.matcher.unwrap_or_else(|| String::from("*")),
                command: rule.command,
                args_text: format_shell_args(&rule.args),
                enabled: rule.enabled,
                scope: match rule.scope {
                    HookScope::Global => String::from("global"),
                    HookScope::Project => String::from("project"),
                },
            })
            .collect()
    }

    pub(in crate::app) fn sync_extensions_config(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let workspace = self.active_workspace_root(store)?;
        self.harness_read().set_active_workspace_root(workspace);
        let settings = store.settings();
        let mcp_servers = self.load_mcp_server_rows();
        if settings.mcp_servers().get_untracked() != mcp_servers {
            settings.mcp_servers().set(mcp_servers);
        }
        let hooks = self.load_hook_rule_rows();
        if settings.hook_rules().get_untracked() != hooks {
            settings.hook_rules().set(hooks);
        }
        let skills = self
            .harness_read()
            .list_skills()
            .map(|list| skill_rows_from_descriptors(&list))
            .unwrap_or_default();
        let conv = store.conversation();
        if conv.discovered_skills().get_untracked() != skills {
            conv.discovered_skills().set(skills);
        }
        Ok(())
    }

    fn reset_mcp_form(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings.draft_mcp_editing_name().set(String::new());
        settings
            .draft_mcp_editing_scope()
            .set(String::from("global"));
        settings.draft_mcp_scope().set(String::from("global"));
        settings.draft_mcp_enabled().set(true);
        settings.draft_mcp_name().set(String::new());
        settings.draft_mcp_transport().set(String::from("stdio"));
        settings.draft_mcp_command().set(String::new());
        settings.draft_mcp_args().set(String::new());
        settings.draft_mcp_cwd().set(String::new());
        settings.draft_mcp_env().set(String::new());
        settings.draft_mcp_headers().set(String::new());
        settings.draft_mcp_url().set(String::new());
        settings.draft_mcp_auth_token().set(String::new());
        settings.draft_mcp_requires_approval().set(true);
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
        let settings = store.settings();
        let workspace = self.active_workspace_root(store)?;

        let name = settings.draft_mcp_name().get_untracked();
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入 MCP 服务名称",
            ))));
        }
        let transport = settings.draft_mcp_transport().get_untracked();
        let command = settings.draft_mcp_command().get_untracked();
        let args_text = settings.draft_mcp_args().get_untracked();
        let cwd_text = settings.draft_mcp_cwd().get_untracked();
        let env_text = settings.draft_mcp_env().get_untracked();
        let headers_text = settings.draft_mcp_headers().get_untracked();
        let url = settings.draft_mcp_url().get_untracked();
        let token = settings.draft_mcp_auth_token().get_untracked();
        let requires_approval = settings.draft_mcp_requires_approval().get_untracked();

        let is_sse = transport.eq_ignore_ascii_case("sse");
        let is_remote = is_sse || transport.eq_ignore_ascii_case("http");
        if is_remote {
            let trimmed_url = url.trim();
            if !(trimmed_url.starts_with("http://") || trimmed_url.starts_with("https://")) {
                return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                    "请输入以 http:// 或 https:// 开头的 MCP 服务地址",
                ))));
            }
        } else if command.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入 MCP 启动命令",
            ))));
        }

        let editing_name = settings.draft_mcp_editing_name().get_untracked();
        let editing_trimmed = editing_name.trim();
        let is_editing = !editing_trimmed.is_empty();
        let old_scope = parse_mcp_scope(&settings.draft_mcp_editing_scope().get_untracked());
        let target_scope = parse_mcp_scope(&settings.draft_mcp_scope().get_untracked());
        let preserved_enabled = if is_editing {
            settings.draft_mcp_enabled().get_untracked()
        } else {
            true
        };
        let lookup_name = if is_editing {
            editing_trimmed
        } else {
            trimmed_name
        };

        let parsed_args = parse_shell_args(&args_text);
        let parsed_cwd = (!cwd_text.trim().is_empty()).then(|| PathBuf::from(cwd_text.trim()));
        let parsed_env = parse_kv_lines(&env_text, '=');
        let parsed_headers = parse_kv_lines(&headers_text, ':');

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let trimmed_name_owned = trimmed_name.to_owned();
            let lookup_name_owned = lookup_name.to_owned();
            let editing_trimmed_owned = editing_trimmed.to_owned();
            let url_owned = url.trim().to_owned();
            let command_owned = command.trim().to_owned();
            let token_owned = (!token.trim().is_empty()).then_some(token);
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                guard.set_active_workspace_root(workspace);
                let existing = guard.list_mcp_server_configs().ok().and_then(|list| {
                    list.into_iter()
                        .find(|s| s.scope == old_scope && s.name == lookup_name_owned)
                });
                let mut cfg = build_mcp_server_config(
                    is_remote,
                    is_sse,
                    &trimmed_name_owned,
                    &url_owned,
                    &command_owned,
                    parsed_args,
                    parsed_cwd,
                    parsed_env,
                    parsed_headers,
                    existing.as_ref(),
                );
                cfg.enabled = preserved_enabled;
                cfg.requires_approval = requires_approval;
                cfg.scope = target_scope;
                let res =
                    guard.upsert_mcp_server_with_auth(target_scope, cfg, token_owned.as_deref());
                if res.is_ok()
                    && is_editing
                    && (editing_trimmed_owned != trimmed_name_owned || old_scope != target_scope)
                {
                    let _ = guard.remove_mcp_server(old_scope, &editing_trimmed_owned);
                }
                let rows = collect_mcp_server_rows(&guard);
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::McpRowsLoaded {
                        rows,
                        toast: Some((
                            "success",
                            format!("已保存并同步 MCP 服务 `{trimmed_name_owned}`"),
                        )),
                        clear_draft: true,
                    },
                    Err(err) => SettingsMsg::McpRowsLoaded {
                        rows,
                        toast: Some(("error", err.to_string())),
                        clear_draft: false,
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }

        let guard = self.harness_read();
        guard.set_active_workspace_root(workspace);
        let existing = guard.list_mcp_server_configs().ok().and_then(|list| {
            list.into_iter()
                .find(|s| s.scope == old_scope && s.name == lookup_name)
        });

        let mut cfg = build_mcp_server_config(
            is_remote,
            is_sse,
            trimmed_name,
            url.trim(),
            command.trim(),
            parsed_args,
            parsed_cwd,
            parsed_env,
            parsed_headers,
            existing.as_ref(),
        );
        cfg.enabled = preserved_enabled;
        cfg.requires_approval = requires_approval;
        cfg.scope = target_scope;

        let _status = guard.upsert_mcp_server_with_auth(
            target_scope,
            cfg,
            (!token.trim().is_empty()).then_some(token.as_str()),
        )?;
        if is_editing && (editing_trimmed != trimmed_name || old_scope != target_scope) {
            let _ = guard.remove_mcp_server(old_scope, editing_trimmed);
        }
        drop(guard);

        Self::reset_mcp_form(store);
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
        self.edit_mcp_server_in_scope(window_id, cx, name, "")
    }

    pub fn edit_mcp_server_in_scope(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
        scope: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let settings = session.store.settings();
        if let Some(found) = settings
            .mcp_servers()
            .get_untracked()
            .into_iter()
            .find(|row| row.name == name && (scope.is_empty() || row.scope == scope))
        {
            let target_scope = parse_mcp_scope(&found.scope);
            let full_cfg = self
                .harness_read()
                .list_mcp_server_configs()
                .ok()
                .and_then(|list| {
                    list.into_iter()
                        .find(|s| s.name == found.name && s.scope == target_scope)
                });
            settings.draft_mcp_editing_name().set(found.name.clone());
            settings.draft_mcp_editing_scope().set(found.scope.clone());
            settings.draft_mcp_scope().set(found.scope);
            settings.draft_mcp_enabled().set(found.enabled);
            settings.draft_mcp_name().set(found.name);
            settings.draft_mcp_transport().set(found.transport);
            settings.draft_mcp_command().set(found.command);
            settings.draft_mcp_args().set(found.args_text);
            settings.draft_mcp_url().set(found.url);
            settings.draft_mcp_auth_token().set(String::new());
            settings
                .draft_mcp_requires_approval()
                .set(found.requires_approval);
            match full_cfg.map(|c| c.transport) {
                Some(McpTransportConfig::Stdio { cwd, env, .. }) => {
                    settings.draft_mcp_cwd().set(
                        cwd.map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    );
                    settings.draft_mcp_env().set(format_kv_lines(&env, '='));
                    settings.draft_mcp_headers().set(String::new());
                }
                Some(McpTransportConfig::Http { headers, .. }) => {
                    settings.draft_mcp_cwd().set(String::new());
                    settings.draft_mcp_env().set(String::new());
                    settings
                        .draft_mcp_headers()
                        .set(format_kv_lines(&headers, ':'));
                }
                None => {
                    settings.draft_mcp_cwd().set(String::new());
                    settings.draft_mcp_env().set(String::new());
                    settings.draft_mcp_headers().set(String::new());
                }
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn cancel_edit_mcp_server(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        Self::reset_mcp_form(session.store);
        cx.flush_reactive()?;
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
        let parsed_scope = parse_mcp_scope(scope);
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let name_owned = name.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                guard.set_active_workspace_root(workspace);
                let res = guard.set_mcp_server_enabled(parsed_scope, &name_owned, enabled);
                let rows = collect_mcp_server_rows(&guard);
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::McpRowsLoaded {
                        rows,
                        toast: Some((
                            "info",
                            if enabled {
                                format!("已启用 MCP 服务 `{name_owned}`")
                            } else {
                                format!("已停用 MCP 服务 `{name_owned}`")
                            },
                        )),
                        clear_draft: false,
                    },
                    Err(err) => SettingsMsg::McpRowsLoaded {
                        rows,
                        toast: Some(("error", err.to_string())),
                        clear_draft: false,
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let guard = self.harness_read();
        guard.set_active_workspace_root(workspace);
        guard.set_mcp_server_enabled(parsed_scope, name, enabled)?;
        drop(guard);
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
        let settings = store.settings();
        let workspace = self.active_workspace_root(store)?;
        let parsed_scope = parse_mcp_scope(scope);
        let clear_draft = settings.draft_mcp_editing_name().get_untracked() == name
            && settings.draft_mcp_editing_scope().get_untracked() == scope;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let name_owned = name.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                guard.set_active_workspace_root(workspace);
                let res = guard.remove_mcp_server(parsed_scope, &name_owned);
                let rows = collect_mcp_server_rows(&guard);
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::McpRowsLoaded {
                        rows,
                        toast: Some(("info", format!("已删除 MCP 服务 `{name_owned}`"))),
                        clear_draft,
                    },
                    Err(err) => SettingsMsg::McpRowsLoaded {
                        rows,
                        toast: Some(("error", err.to_string())),
                        clear_draft: false,
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let guard = self.harness_read();
        guard.set_active_workspace_root(workspace);
        guard.remove_mcp_server(parsed_scope, name)?;
        drop(guard);
        if clear_draft {
            Self::reset_mcp_form(store);
        }
        self.sync_extensions_config(store)?;
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(store, "info", format!("已删除 MCP 服务 `{name}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    fn reset_hook_form(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings.draft_editing_hook_id().set(String::new());
        settings.draft_hook_scope().set(String::from("global"));
        settings.draft_hook_enabled().set(true);
        settings.draft_hook_id().set(String::new());
        settings.draft_hook_event().set(String::from("PreToolUse"));
        settings.draft_hook_matcher().set(String::from("*"));
        settings.draft_hook_command().set(String::new());
        settings.draft_hook_args().set(String::new());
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
        let settings = store.settings();
        let workspace = self.active_workspace_root(store)?;
        self.harness_read().set_active_workspace_root(workspace);

        let id = settings.draft_hook_id().get_untracked();
        let trimmed_id = id.trim();
        if trimmed_id.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入钩子规则标识",
            ))));
        }
        let event = settings.draft_hook_event().get_untracked();
        let matcher = settings.draft_hook_matcher().get_untracked();
        let command = settings.draft_hook_command().get_untracked();
        if command.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入钩子执行命令",
            ))));
        }
        let args_text = settings.draft_hook_args().get_untracked();

        let event_enum = match event.trim() {
            "PreToolUse" | "pre_tool_use" => HookEvent::PreToolUse,
            "PostToolUse" | "post_tool_use" => HookEvent::PostToolUse,
            "PostToolUseFailure" | "post_tool_use_failure" => HookEvent::PostToolUseFailure,
            "SessionStart" | "session_start" => HookEvent::SessionStart,
            "TurnEnd" | "turn_end" => HookEvent::TurnEnd,
            _ => {
                return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                    "不支持的钩子生命周期事件",
                ))));
            }
        };

        let editing_id = settings.draft_editing_hook_id().get_untracked();
        let editing_trimmed = editing_id.trim();
        let is_editing = !editing_trimmed.is_empty();
        let target_scope = parse_hook_scope(&settings.draft_hook_scope().get_untracked());
        let preserved_enabled = if is_editing {
            settings.draft_hook_enabled().get_untracked()
        } else {
            true
        };
        let lookup_id = if is_editing {
            editing_trimmed
        } else {
            trimmed_id
        };
        let existing = self.harness_read().list_hooks().ok().and_then(|list| {
            list.into_iter()
                .find(|r| r.scope == target_scope && r.id == lookup_id)
        });

        let matcher_opt = {
            let m = matcher.trim();
            (!m.is_empty()).then(|| m.to_owned())
        };
        let args = parse_shell_args(&args_text);
        let rule = HookRule {
            id: trimmed_id.to_owned(),
            event: event_enum,
            matcher: matcher_opt,
            matcher_kind: existing
                .as_ref()
                .map(|r| r.matcher_kind)
                .unwrap_or(HookMatcherKind::Glob),
            command: command.trim().to_owned(),
            args,
            timeout_ms: existing
                .as_ref()
                .map(|r| r.timeout_ms)
                .unwrap_or(DEFAULT_HOOK_TIMEOUT_MS),
            enabled: preserved_enabled,
            env: existing.as_ref().map(|r| r.env.clone()).unwrap_or_default(),
            cwd: existing.and_then(|r| r.cwd),
            scope: target_scope,
        };
        self.harness_read().upsert_hook(target_scope, rule)?;
        if is_editing && editing_trimmed != trimmed_id {
            let _ = self
                .harness_read()
                .remove_hook(target_scope, editing_trimmed);
        }

        Self::reset_hook_form(store);
        self.sync_extensions_config(store)?;
        self.show_toast(store, "success", format!("已保存钩子规则 `{trimmed_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_hook_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
        scope: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let settings = session.store.settings();
        if let Some(found) = settings
            .hook_rules()
            .get_untracked()
            .into_iter()
            .find(|row| row.id == id && (scope.is_empty() || row.scope == scope))
        {
            settings.draft_editing_hook_id().set(found.id.clone());
            settings.draft_hook_scope().set(found.scope);
            settings.draft_hook_enabled().set(found.enabled);
            settings.draft_hook_id().set(found.id);
            settings.draft_hook_event().set(found.event);
            settings.draft_hook_matcher().set(found.matcher);
            settings.draft_hook_command().set(found.command);
            settings.draft_hook_args().set(found.args_text);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn cancel_edit_hook_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        Self::reset_hook_form(session.store);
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
        self.harness_read().set_active_workspace_root(workspace);
        self.harness_read()
            .set_hook_enabled(parse_hook_scope(scope), id, enabled)?;
        self.sync_extensions_config(store)?;
        self.show_toast(
            store,
            "info",
            if enabled {
                format!("已启用钩子规则 `{id}`")
            } else {
                format!("已停用钩子规则 `{id}`")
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
        let settings = store.settings();
        let workspace = self.active_workspace_root(store)?;
        self.harness_read().set_active_workspace_root(workspace);
        self.harness_read()
            .remove_hook(parse_hook_scope(scope), id)?;
        if settings.draft_editing_hook_id().get_untracked() == id
            && settings.draft_hook_scope().get_untracked() == scope
        {
            Self::reset_hook_form(store);
        }
        self.sync_extensions_config(store)?;
        self.show_toast(store, "info", format!("已删除钩子规则 `{id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    fn reset_skill_form(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings.draft_editing_skill_name().set(String::new());
        settings.draft_skill_scope().set(String::from("global"));
        settings.draft_skill_name().set(String::new());
        settings.draft_skill_description().set(String::new());
        settings.draft_skill_body().set(String::new());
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
        let settings = store.settings();
        let workspace = self.active_workspace_root(store)?;
        let name = settings.draft_skill_name().get_untracked();
        let trimmed_name = name.trim().to_owned();
        let desc = settings.draft_skill_description().get_untracked();
        let body = settings.draft_skill_body().get_untracked();
        let editing_name = settings.draft_editing_skill_name().get_untracked();
        let editing_trimmed = editing_name.trim().to_owned();
        let is_editing = !editing_trimmed.is_empty();
        let is_workspace = settings
            .draft_skill_scope()
            .get_untracked()
            .eq_ignore_ascii_case("workspace");

        {
            let guard = self.harness_read();
            guard.set_active_workspace_root(workspace);
            if is_workspace {
                guard.create_workspace_skill(&trimmed_name, &desc, &body)?;
                if is_editing && editing_trimmed != trimmed_name {
                    let _ = guard.delete_workspace_skill(&editing_trimmed);
                }
            } else {
                guard.create_global_skill(&trimmed_name, &desc, &body)?;
                if is_editing && editing_trimmed != trimmed_name {
                    let _ = guard.delete_global_skill(&editing_trimmed);
                }
            }
        }

        Self::reset_skill_form(store);
        self.sync_extensions_config(store)?;
        let scope_label = if is_workspace { "工作区" } else { "全局" };
        self.show_toast(
            store,
            "success",
            if is_editing {
                format!("已更新{scope_label}技能 `/{trimmed_name}`")
            } else {
                format!("已创建{scope_label}技能 `/{trimmed_name}`")
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_global_skill_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
    ) -> Result<(), DesktopError> {
        self.edit_skill_action(window_id, cx, name, "全局")
    }

    pub fn edit_skill_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
        source: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let workspace = self.active_workspace_root(store)?;
        let guard = self.harness_read();
        guard.set_active_workspace_root(workspace);
        let skills = guard.list_skills()?;
        drop(guard);
        let want_scope = match source.trim() {
            "工作区" | "项目" | "workspace" => Some(SkillScope::Workspace),
            "全局" | "global" => Some(SkillScope::Global),
            _ => None,
        };
        let found = skills
            .into_iter()
            .find(|s| s.name == name && want_scope.is_none_or(|scope| s.scope == scope));
        let Some(skill) = found else {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "未找到可编辑的技能 `/{name}`"
            ))));
        };
        settings.draft_editing_skill_name().set(skill.name.clone());
        settings.draft_skill_scope().set(match skill.scope {
            SkillScope::Global => String::from("global"),
            SkillScope::Workspace => String::from("workspace"),
        });
        settings.draft_skill_name().set(skill.name);
        settings.draft_skill_description().set(skill.description);
        settings.draft_skill_body().set(skill.body);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_edit_global_skill_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        Self::reset_skill_form(session.store);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn preview_skill_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
        source: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let workspace = self.active_workspace_root(store)?;
        let guard = self.harness_read();
        guard.set_active_workspace_root(workspace);
        let skills = guard.list_skills()?;
        drop(guard);

        let want_scope = match source.trim() {
            "全局" => Some(SkillScope::Global),
            "工作区" | "项目" => Some(SkillScope::Workspace),
            _ => None,
        };
        let found = skills
            .iter()
            .find(|s| s.name == name && want_scope.is_none_or(|scope| s.scope == scope))
            .or_else(|| skills.iter().find(|s| s.name == name));
        let Some(skill) = found else {
            self.show_toast(store, "warning", format!("未找到技能 `/{name}` 的内容"));
            cx.flush_reactive()?;
            return Ok(());
        };
        let source_label = match skill.scope {
            SkillScope::Global => "全局",
            SkillScope::Workspace => "工作区",
        };
        let settings = store.settings();
        settings.preview_skill_name().set(skill.name.clone());
        settings.preview_skill_source().set(source_label.to_owned());
        settings
            .preview_skill_description()
            .set(skill.description.clone());
        settings.preview_skill_body().set(skill.body.clone());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn close_skill_preview_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let settings = session.store.settings();
        settings.preview_skill_name().set(String::new());
        settings.preview_skill_source().set(String::new());
        settings.preview_skill_description().set(String::new());
        settings.preview_skill_body().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn reconnect_mcp_server(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let name_trimmed = name.trim().to_owned();
        if name_trimmed.is_empty() {
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let workspace = self.active_workspace_root(store)?;
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                guard.set_active_workspace_root(workspace);
                let outcome = guard.connect_mcp_server(&name_trimmed);
                let rows = collect_mcp_server_rows(&guard);
                drop(guard);
                let toast = match outcome {
                    Ok(status) if status.connected => Some((
                        "success",
                        format!(
                            "已连接 MCP 服务 `{name_trimmed}`（{} 个工具）",
                            status.tool_names.len()
                        ),
                    )),
                    Ok(status) => Some((
                        "warning",
                        status
                            .last_error
                            .unwrap_or_else(|| format!("MCP 服务 `{name_trimmed}` 尚未建立连接")),
                    )),
                    Err(err) => Some((
                        "error",
                        format!("连接 MCP 服务 `{name_trimmed}` 失败：{err}"),
                    )),
                };
                dispatch_ctx.dispatch(
                    SettingsMsg::McpRowsLoaded {
                        rows,
                        toast,
                        clear_draft: false,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let workspace = self.active_workspace_root(store)?;
        let guard = self.harness_read();
        guard.set_active_workspace_root(workspace);
        let outcome = guard.connect_mcp_server(&name_trimmed);
        let rows = collect_mcp_server_rows(&guard);
        drop(guard);
        store.settings().mcp_servers().set(rows);
        match outcome {
            Ok(status) if status.connected => {
                self.show_toast(
                    store,
                    "success",
                    format!(
                        "已连接 MCP 服务 `{name_trimmed}`（{} 个工具）",
                        status.tool_names.len()
                    ),
                );
            }
            Ok(status) => {
                self.show_toast(
                    store,
                    "warning",
                    status
                        .last_error
                        .unwrap_or_else(|| format!("MCP 服务 `{name_trimmed}` 尚未建立连接")),
                );
            }
            Err(err) => {
                self.show_toast(
                    store,
                    "error",
                    format!("连接 MCP 服务 `{name_trimmed}` 失败：{err}"),
                );
            }
        }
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
        let workspace = self.active_workspace_root(store)?;
        let guard = self.harness_read();
        guard.set_active_workspace_root(workspace);
        let skills = guard.list_skills().unwrap_or_default();
        let is_workspace_first = skills
            .iter()
            .find(|s| s.name == name)
            .is_some_and(|s| s.scope == SkillScope::Workspace);
        let label = if is_workspace_first {
            if !guard.delete_workspace_skill(name)? {
                let _ = guard.delete_global_skill(name)?;
                "全局"
            } else {
                "工作区"
            }
        } else if guard.delete_global_skill(name)? {
            "全局"
        } else if guard.delete_workspace_skill(name).unwrap_or(false) {
            "工作区"
        } else {
            "全局"
        };
        drop(guard);
        if store.settings().draft_editing_skill_name().get_untracked() == name {
            Self::reset_skill_form(store);
        }
        self.sync_extensions_config(store)?;
        self.show_toast(store, "info", format!("已删除{label}技能 `/{name}`"));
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
        session
            .store
            .conversation()
            .draft_prompt()
            .set(format!("/{name} "));
        self.select_tab(window_id, cx, WorkbenchTab::Conversation)?;
        Ok(())
    }

    pub(in crate::app) fn reset_mcp_form_fields(store: Store<WorkbenchStore>) {
        Self::reset_mcp_form(store);
    }
}

pub(in crate::app) fn collect_mcp_server_rows(harness: &LiliaHarnessRuntime) -> Vec<McpServerRow> {
    let live_statuses = harness.list_mcp_servers().unwrap_or_default();
    let mut status_by_scope_name = std::collections::HashMap::new();
    let mut status_by_name = std::collections::HashMap::new();
    for status in &live_statuses {
        let scope = match status.scope {
            McpConfigScope::Global => "global",
            McpConfigScope::Project => "project",
        };
        status_by_scope_name.insert((scope, status.name.as_str()), status);
        status_by_name.insert(status.name.as_str(), status);
    }

    let Ok(configs) = harness.list_mcp_server_configs() else {
        return Vec::new();
    };
    configs
        .into_iter()
        .map(|cfg| {
            let scope = match cfg.scope {
                McpConfigScope::Global => "global",
                McpConfigScope::Project => "project",
            };
            let live = status_by_scope_name
                .get(&(scope, cfg.name.as_str()))
                .or_else(|| status_by_name.get(cfg.name.as_str()))
                .copied();
            let connected = live.is_some_and(|s| s.connected);
            let tool_names = live.map(|s| s.tool_names.clone()).unwrap_or_default();
            let last_error = live.and_then(|s| s.last_error.clone()).unwrap_or_default();
            match cfg.transport {
                McpTransportConfig::Stdio { command, args, .. } => {
                    let args_text = format_shell_args(&args);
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
                        connected,
                        tool_names,
                        last_error,
                    }
                }
                McpTransportConfig::Http {
                    url,
                    auth_credential_key,
                    ..
                } => McpServerRow {
                    name: cfg.name,
                    transport: if cfg.legacy_sse {
                        String::from("sse")
                    } else {
                        String::from("http")
                    },
                    command: String::new(),
                    args_text: String::new(),
                    target_summary: url.clone(),
                    url,
                    enabled: cfg.enabled,
                    requires_approval: cfg.requires_approval,
                    scope: scope.to_owned(),
                    has_auth_token: auth_credential_key
                        .as_deref()
                        .is_some_and(|key| harness.has_mcp_auth_token(key)),
                    connected,
                    tool_names,
                    last_error,
                },
            }
        })
        .collect()
}

fn uninstall_plugin_blocking(harness: &LiliaHarnessRuntime, trimmed: &str) -> Result<(), String> {
    let scope_manager = harness.scope_manager();
    for snap in scope_manager.snapshots() {
        if snap.plugin_id == trimmed {
            let _ = scope_manager.dispose_scope_blocking(&snap.scope_id, Duration::from_secs(5));
        }
    }

    let plugins_root = harness.plugins_dir();
    let target_dir = plugins_root.join(trimmed);
    if target_dir.exists() {
        let sandbox = WorkspaceSandbox::new(&plugins_root)
            .map_err(|err| format!("无法访问扩展目录：{err}"))?;
        let target_canon = sandbox
            .resolve_existing(trimmed)
            .map_err(|err| format!("无法定位扩展目录：{err}"))?;
        if target_canon == sandbox.root() {
            return Err(String::from("扩展目录路径超出允许范围"));
        }
        std::fs::remove_dir_all(&target_canon).map_err(|err| format!("删除扩展目录失败：{err}"))?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_mcp_server_config(
    is_remote: bool,
    is_sse: bool,
    trimmed_name: &str,
    url: &str,
    command: &str,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    env: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    existing: Option<&McpServerConfig>,
) -> McpServerConfig {
    if is_remote {
        let mut base = McpServerConfig::http(trimmed_name, url);
        base.legacy_sse = is_sse;
        if let McpTransportConfig::Http {
            auth_credential_key,
            headers: target_headers,
            auth_header,
            auth_scheme,
            ..
        } = &mut base.transport
        {
            *target_headers = headers;
            if let Some(McpTransportConfig::Http {
                auth_credential_key: prev_key,
                auth_header: prev_ah,
                auth_scheme: prev_as,
                ..
            }) = existing.map(|e| &e.transport)
            {
                *auth_credential_key = prev_key.clone();
                *auth_header = prev_ah.clone();
                *auth_scheme = prev_as.clone();
            }
        }
        base
    } else {
        let mut base = McpServerConfig::stdio(trimmed_name, command, args);
        if let McpTransportConfig::Stdio {
            env: target_env,
            cwd: target_cwd,
            ..
        } = &mut base.transport
        {
            *target_env = env;
            *target_cwd = cwd;
        }
        base
    }
}

fn parse_shell_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if q == '"' && ch == '\\' && chars.peek() == Some(&'"') {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch.is_whitespace() {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    in_token = true;
                } else if ch == '\\' && matches!(chars.peek(), Some(' ' | '\t' | '"' | '\'')) {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                        in_token = true;
                    }
                } else {
                    current.push(ch);
                    in_token = true;
                }
            }
        }
    }
    if in_token {
        args.push(current);
    }
    args
}

fn format_shell_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty() || arg.chars().any(|c| c.is_whitespace() || c == '"') {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_kv_lines(raw: &str, default_sep: char) -> BTreeMap<String, String> {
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

fn format_kv_lines(map: &BTreeMap<String, String>, sep: char) -> String {
    map.iter()
        .map(|(k, v)| {
            if sep == ':' {
                format!("{k}: {v}")
            } else {
                format!("{k}={v}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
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
