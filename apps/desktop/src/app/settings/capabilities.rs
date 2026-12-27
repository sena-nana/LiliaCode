use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lilia_harness::{
    DEFAULT_HOOK_TIMEOUT_MS, HarnessError, HookEvent, HookHandler, HookMatcherKind, HookPayload,
    HookRule, HookScope, LiliaHarnessRuntime, McpConfigScope, McpOAuthConfig, McpServerConfig,
    McpTransportConfig, PluginStart, ProjectCommand, ReloadOptions, ScaffoldPluginRequest,
    SkillDescriptor, SkillScope, UserPluginKind, WindowWorkspace, WorkspaceSandbox,
};
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::{DesktopError, LiliaDesktopApp};
use crate::composer::skill_rows_from_descriptors;
use crate::messages::SettingsMsg;
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, HookRuleExtra, HookRuleRow,
    McpElicitationFieldRow, McpElicitationRow, McpServerExtra, McpServerRow, SettingsEditor,
    SettingsStoreStoreFields, SkillDetailRow, SkillParseWarningRow, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};

/// The form edits only the main field; what it does not show is kept from the saved rule.
fn draft_hook_handler(store: Store<WorkbenchStore>, existing: Option<&HookHandler>) -> HookHandler {
    let settings = store.settings();
    match settings.draft_hook_kind().get_untracked().as_str() {
        "http" => {
            let next_url = settings.draft_hook_url().get_untracked().trim().to_owned();
            match existing.cloned() {
                Some(HookHandler::Http {
                    headers,
                    allowed_env_vars,
                    ..
                }) => HookHandler::Http {
                    url: next_url,
                    headers,
                    allowed_env_vars,
                },
                _ => HookHandler::Http {
                    url: next_url,
                    headers: BTreeMap::new(),
                    allowed_env_vars: Vec::new(),
                },
            }
        }
        "prompt" => HookHandler::Prompt {
            prompt: settings
                .draft_hook_prompt()
                .get_untracked()
                .trim()
                .to_owned(),
            model: match existing {
                Some(HookHandler::Prompt { model, .. }) => model.clone(),
                _ => None,
            },
        },
        _ => HookHandler::Command,
    }
}

/// How long the user may take in the browser.
const SIGN_IN_WAIT: Duration = Duration::from_secs(180);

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
                        error: Some(err.user_message()),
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
                        error: Some(err.user_message()),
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
        let plugin_id = plugin_id.to_owned();
        self.start_plugin(window_id, cx, move |harness| {
            let receipt = harness.reload_user_plugin_live(&plugin_id, &ReloadOptions::default())?;
            Ok(format!("已重载扩展 `{}`", receipt.plugin_id))
        })
    }

    pub fn allow_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        seen: PluginStart,
    ) -> Result<(), DesktopError> {
        self.allow_plugins(window_id, cx, vec![seen])
    }

    pub(in crate::app) fn start_plugin(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        start: impl FnOnce(&LiliaHarnessRuntime) -> Result<String, HarnessError> + Send + 'static,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = start(&guard);
                let introspection = guard.inspect_runtime().ok();
                drop(guard);
                let (toast_tone, toast_msg, error) = match outcome {
                    Ok(started) => ("success", started, None),
                    Err(err) => ("error", String::new(), Some(err.user_message())),
                };
                let msg = SettingsMsg::PluginOperationCompleted {
                    toast_tone,
                    toast_msg,
                    introspection,
                    error,
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let started = start(&self.harness_read());
        self.sync_runtime_introspection(store)?;
        self.show_toast(store, "success", started?);
        self.refresh_plugin_interfaces(cx)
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
                    .map_err(|err| err.user_message());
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
        self.refresh_plugin_interfaces(cx)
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
                    .map_err(|err| err.user_message());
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
        self.refresh_plugin_interfaces(cx)
    }

    pub(in crate::app) fn load_mcp_server_rows(
        &self,
        workspace: &WindowWorkspace,
    ) -> Vec<McpServerRow> {
        collect_mcp_server_rows(&self.harness_read(), workspace)
    }

    pub(in crate::app) fn load_hook_rule_rows_and_extras(
        &self,
        workspace: &WindowWorkspace,
    ) -> (Vec<HookRuleRow>, BTreeMap<String, HookRuleExtra>) {
        let guard = self.harness_read();
        let hooks = guard.settings_of(workspace);
        let Ok(rules) = hooks.list_hooks() else {
            return (Vec::new(), BTreeMap::new());
        };
        let mut rows = Vec::with_capacity(rules.len());
        let mut extras = BTreeMap::new();
        for rule in rules {
            let scope_str = match rule.scope {
                HookScope::Global => String::from("global"),
                HookScope::Project => String::from("project"),
            };
            let key = format!("{scope_str}::{}", rule.id);
            let matcher_kind = match rule.matcher_kind {
                HookMatcherKind::Exact => String::from("exact"),
                HookMatcherKind::Glob => String::from("glob"),
                HookMatcherKind::Regex => String::from("regex"),
            };
            let cwd = rule
                .cwd
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let env_text = format_kv_lines(&rule.env, '=');
            let (kind, url, prompt) = match &rule.handler {
                HookHandler::Command => ("command", String::new(), String::new()),
                HookHandler::Http { url, .. } => ("http", url.clone(), String::new()),
                HookHandler::Prompt { prompt, .. } => ("prompt", String::new(), prompt.clone()),
            };
            extras.insert(
                key,
                HookRuleExtra {
                    matcher_kind,
                    timeout_ms: rule.timeout_ms,
                    cwd,
                    env_text,
                    kind: kind.to_owned(),
                    url,
                    prompt,
                },
            );
            rows.push(HookRuleRow {
                allowed: hooks.hook_is_allowed(&rule),
                shown: rule.project_command(),
                id: rule.id,
                event: rule.event.as_str().to_owned(),
                matcher: rule.matcher.unwrap_or_else(|| String::from("*")),
                command: match rule.handler {
                    HookHandler::Command => rule.command,
                    HookHandler::Http { url, .. } => url,
                    HookHandler::Prompt { prompt, .. } => prompt,
                },
                args_text: format_shell_args(&rule.args),
                enabled: rule.enabled,
                scope: scope_str,
            });
        }
        (rows, extras)
    }

    pub(in crate::app) fn sync_skills_from_report(&self, store: Store<WorkbenchStore>) {
        let settings = store.settings();
        let conv = store.conversation();
        match self.harness_read().discover_skills_with_report() {
            Ok(report) => {
                let active = skill_rows_from_descriptors(report.registry.list());
                if conv.composer().discovered_skills().get_untracked() != active {
                    conv.composer().discovered_skills().set(active);
                }
                let details: Vec<SkillDetailRow> = report
                    .all_skills
                    .iter()
                    .map(skill_detail_row_from_descriptor)
                    .collect();
                if settings.skill_details().get_untracked() != details {
                    settings.skill_details().set(details);
                }
                let warnings: Vec<SkillParseWarningRow> = report
                    .warnings
                    .iter()
                    .map(|w| SkillParseWarningRow {
                        path: w.path.to_string_lossy().into_owned(),
                        scope: match w.scope {
                            SkillScope::Global => String::from("全局"),
                            SkillScope::Workspace => String::from("工作区"),
                        },
                        reason: w.reason.clone(),
                    })
                    .collect();
                if settings.skill_warnings().get_untracked() != warnings {
                    settings.skill_warnings().set(warnings);
                }
            }
            Err(_) => {
                let skills = self
                    .harness_read()
                    .list_skills()
                    .map(|list| skill_rows_from_descriptors(&list))
                    .unwrap_or_default();
                if conv.composer().discovered_skills().get_untracked() != skills {
                    conv.composer().discovered_skills().set(skills);
                }
            }
        }
    }

    pub(crate) fn sync_extensions_config(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let workspace = self.use_window_workspace(store)?;
        let guard = self.harness_read();
        let mcp_servers = collect_mcp_server_rows(&guard, &workspace);
        let (mcp_extras, mcp_elicitations) =
            collect_mcp_extras_and_elicitations(&guard, &workspace);
        drop(guard);

        let settings = store.settings();
        if settings.mcp_servers().get_untracked() != mcp_servers {
            settings.mcp_servers().set(mcp_servers);
        }
        if settings.mcp_extras().get_untracked() != mcp_extras {
            settings.mcp_extras().set(mcp_extras);
        }
        if settings.mcp_elicitations().get_untracked() != mcp_elicitations {
            settings.mcp_elicitations().set(mcp_elicitations);
        }
        let (hooks, hook_extras) = self.load_hook_rule_rows_and_extras(&workspace);
        if settings.hook_rules().get_untracked() != hooks {
            settings.hook_rules().set(hooks);
        }
        if settings.hook_extras().get_untracked() != hook_extras {
            settings.hook_extras().set(hook_extras);
        }
        self.sync_skills_from_report(store);
        Ok(())
    }

    pub(super) fn reset_mcp_form(store: Store<WorkbenchStore>) {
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
        settings.draft_mcp_auth_header().set(String::new());
        settings.draft_mcp_auth_scheme().set(String::new());
        settings.draft_mcp_timeout_ms().set(String::from("30000"));
        settings.draft_mcp_oauth_client_id().set(String::new());
        settings.draft_mcp_oauth_auth_url().set(String::new());
        settings.draft_mcp_oauth_token_url().set(String::new());
        settings.draft_mcp_oauth_scopes().set(String::new());
        settings.draft_mcp_requires_approval().set(true);
        settings.active_editor().set(SettingsEditor::None);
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
        let workspace = self.window_workspace(store)?;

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
        let auth_header_raw = settings.draft_mcp_auth_header().get_untracked();
        let auth_scheme_raw = settings.draft_mcp_auth_scheme().get_untracked();
        let timeout_raw = settings.draft_mcp_timeout_ms().get_untracked();
        let oauth_client_id = settings.draft_mcp_oauth_client_id().get_untracked();
        let oauth_auth_url = settings.draft_mcp_oauth_auth_url().get_untracked();
        let oauth_token_url = settings.draft_mcp_oauth_token_url().get_untracked();
        let oauth_scopes = settings.draft_mcp_oauth_scopes().get_untracked();
        let requires_approval = settings.draft_mcp_requires_approval().get_untracked();
        let timeout_ms = parse_positive_timeout_ms(&timeout_raw, 30_000, "MCP 超时时间")?;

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

        let seen = seen_server(store, lookup_name, old_scope);

        let parsed_args = parse_shell_args(&args_text);
        let parsed_cwd = (!cwd_text.trim().is_empty()).then(|| PathBuf::from(cwd_text.trim()));
        let parsed_env = parse_kv_lines(&env_text, '=');
        let parsed_headers = parse_kv_lines(&headers_text, ':');
        let auth_header_opt =
            (!auth_header_raw.trim().is_empty()).then(|| auth_header_raw.trim().to_owned());
        let auth_scheme_opt =
            (!auth_scheme_raw.trim().is_empty()).then(|| auth_scheme_raw.trim().to_owned());
        let oauth_draft = McpOAuthDraft {
            client_id: oauth_client_id,
            auth_url: oauth_auth_url,
            token_url: oauth_token_url,
            scopes: oauth_scopes,
        };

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
                let existing = guard
                    .settings_of(&workspace)
                    .list_mcp_server_configs()
                    .ok()
                    .and_then(|list| {
                        list.into_iter()
                            .find(|s| s.scope == old_scope && s.name == lookup_name_owned)
                    });
                if let Err(err) = check_seen(&trimmed_name_owned, existing.as_ref(), seen.as_ref())
                {
                    dispatch_ctx.dispatch(
                        SettingsMsg::McpRowsLoaded {
                            rows: collect_mcp_server_rows(&guard, &workspace),
                            toast: Some(("error", err.to_string())),
                            clear_draft: false,
                        }
                        .into(),
                    );
                    return;
                }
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
                    auth_header_opt,
                    auth_scheme_opt,
                    timeout_ms,
                    &oauth_draft,
                    existing.as_ref(),
                );
                cfg.enabled = preserved_enabled;
                cfg.requires_approval = requires_approval;
                cfg.scope = target_scope;
                let directory = guard.settings_of(&workspace);
                let res = if is_editing {
                    directory.replace_mcp_server(
                        (old_scope, &editing_trimmed_owned),
                        target_scope,
                        cfg,
                        token_owned.as_deref(),
                    )
                } else {
                    directory.upsert_mcp_server(target_scope, cfg, token_owned.as_deref())
                };
                let rows = collect_mcp_server_rows(&guard, &workspace);
                let (extras, elicitations) =
                    collect_mcp_extras_and_elicitations(&guard, &workspace);
                drop(guard);
                dispatch_ctx.dispatch(
                    SettingsMsg::McpExtrasSynced {
                        extras,
                        elicitations,
                    }
                    .into(),
                );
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
        let existing = guard
            .settings_of(&workspace)
            .list_mcp_server_configs()
            .ok()
            .and_then(|list| {
                list.into_iter()
                    .find(|s| s.scope == old_scope && s.name == lookup_name)
            });
        check_seen(trimmed_name, existing.as_ref(), seen.as_ref())?;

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
            auth_header_opt,
            auth_scheme_opt,
            timeout_ms,
            &oauth_draft,
            existing.as_ref(),
        );
        cfg.enabled = preserved_enabled;
        cfg.requires_approval = requires_approval;
        cfg.scope = target_scope;

        let token = (!token.trim().is_empty()).then_some(token.as_str());
        let directory = guard.settings_of(&workspace);
        if is_editing {
            directory.replace_mcp_server((old_scope, editing_trimmed), target_scope, cfg, token)?;
        } else {
            directory.upsert_mcp_server(target_scope, cfg, token)?;
        }
        drop(directory);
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
        let workspace = self.window_workspace(session.store)?;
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
                .settings_of(&workspace)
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
            settings.draft_mcp_timeout_ms().set(
                full_cfg
                    .as_ref()
                    .map(|c| c.timeout_ms.to_string())
                    .unwrap_or_else(|| String::from("30000")),
            );
            if let Some(oauth) = full_cfg.as_ref().and_then(|c| c.oauth.as_ref()) {
                settings
                    .draft_mcp_oauth_client_id()
                    .set(oauth.client_id.clone());
                settings
                    .draft_mcp_oauth_auth_url()
                    .set(oauth.auth_url.clone().unwrap_or_default());
                settings
                    .draft_mcp_oauth_token_url()
                    .set(oauth.token_url.clone().unwrap_or_default());
                settings
                    .draft_mcp_oauth_scopes()
                    .set(oauth.scopes.join(" "));
            } else {
                settings.draft_mcp_oauth_client_id().set(String::new());
                settings.draft_mcp_oauth_auth_url().set(String::new());
                settings.draft_mcp_oauth_token_url().set(String::new());
                settings.draft_mcp_oauth_scopes().set(String::new());
            }
            match full_cfg.map(|c| c.transport) {
                Some(McpTransportConfig::Stdio { cwd, env, .. }) => {
                    settings.draft_mcp_cwd().set(
                        cwd.map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    );
                    settings.draft_mcp_env().set(format_kv_lines(&env, '='));
                    settings.draft_mcp_headers().set(String::new());
                    settings.draft_mcp_auth_header().set(String::new());
                    settings.draft_mcp_auth_scheme().set(String::new());
                }
                Some(McpTransportConfig::Http {
                    headers,
                    auth_header,
                    auth_scheme,
                    ..
                }) => {
                    settings.draft_mcp_cwd().set(String::new());
                    settings.draft_mcp_env().set(String::new());
                    settings
                        .draft_mcp_headers()
                        .set(format_kv_lines(&headers, ':'));
                    settings
                        .draft_mcp_auth_header()
                        .set(auth_header.unwrap_or_default());
                    settings
                        .draft_mcp_auth_scheme()
                        .set(auth_scheme.unwrap_or_default());
                }
                None => {
                    settings.draft_mcp_cwd().set(String::new());
                    settings.draft_mcp_env().set(String::new());
                    settings.draft_mcp_headers().set(String::new());
                    settings.draft_mcp_auth_header().set(String::new());
                    settings.draft_mcp_auth_scheme().set(String::new());
                }
            }
            settings.active_editor().set(SettingsEditor::Mcp);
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
        let workspace = self.window_workspace(store)?;
        let parsed_scope = parse_mcp_scope(scope);
        let seen = seen_server(store, name, parsed_scope);
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let name_owned = name.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard.settings_of(&workspace).set_mcp_server_enabled(
                    parsed_scope,
                    &name_owned,
                    enabled,
                    seen.as_ref(),
                );
                let rows = collect_mcp_server_rows(&guard, &workspace);
                let (extras, elicitations) =
                    collect_mcp_extras_and_elicitations(&guard, &workspace);
                drop(guard);
                dispatch_ctx.dispatch(
                    SettingsMsg::McpExtrasSynced {
                        extras,
                        elicitations,
                    }
                    .into(),
                );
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
        guard.settings_of(&workspace).set_mcp_server_enabled(
            parsed_scope,
            name,
            enabled,
            seen.as_ref(),
        )?;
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
        let workspace = self.window_workspace(store)?;
        let parsed_scope = parse_mcp_scope(scope);
        let clear_draft = settings.draft_mcp_editing_name().get_untracked() == name
            && settings.draft_mcp_editing_scope().get_untracked() == scope;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let name_owned = name.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .settings_of(&workspace)
                    .remove_mcp_server(parsed_scope, &name_owned);
                let rows = collect_mcp_server_rows(&guard, &workspace);
                let (extras, elicitations) =
                    collect_mcp_extras_and_elicitations(&guard, &workspace);
                drop(guard);
                dispatch_ctx.dispatch(
                    SettingsMsg::McpExtrasSynced {
                        extras,
                        elicitations,
                    }
                    .into(),
                );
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
        guard
            .settings_of(&workspace)
            .remove_mcp_server(parsed_scope, name)?;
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

    pub(super) fn reset_hook_form(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings.draft_editing_hook_id().set(String::new());
        settings
            .draft_hook_editing_scope()
            .set(String::from("global"));
        settings.draft_hook_scope().set(String::from("global"));
        settings.draft_hook_enabled().set(true);
        settings.draft_hook_id().set(String::new());
        settings.draft_hook_event().set(String::from("PreToolUse"));
        settings.draft_hook_matcher().set(String::from("*"));
        settings.draft_hook_matcher_kind().set(String::from("glob"));
        settings.draft_hook_kind().set(String::from("command"));
        settings.draft_hook_url().set(String::new());
        settings.draft_hook_prompt().set(String::new());
        settings.draft_hook_command().set(String::new());
        settings.draft_hook_args().set(String::new());
        settings.draft_hook_cwd().set(String::new());
        settings.draft_hook_env().set(String::new());
        settings
            .draft_hook_timeout_ms()
            .set(DEFAULT_HOOK_TIMEOUT_MS.to_string());
        settings.draft_hook_test_input().set(String::new());
        settings.active_editor().set(SettingsEditor::None);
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
        let workspace = self.window_workspace(store)?;

        let id = settings.draft_hook_id().get_untracked();
        let trimmed_id = id.trim();
        if trimmed_id.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入钩子规则标识",
            ))));
        }
        let event = settings.draft_hook_event().get_untracked();
        let matcher = settings.draft_hook_matcher().get_untracked();
        let matcher_kind =
            parse_hook_matcher_kind(&settings.draft_hook_matcher_kind().get_untracked());
        if crate::store::draft_hook_action_missing(store) {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先填写钩子要执行的内容",
            ))));
        }
        let command = settings.draft_hook_command().get_untracked();
        let timeout_ms = parse_positive_timeout_ms(
            &settings.draft_hook_timeout_ms().get_untracked(),
            DEFAULT_HOOK_TIMEOUT_MS,
            "Hook 超时时间",
        )?;
        let args_text = settings.draft_hook_args().get_untracked();

        let event_enum = HookEvent::parse(&event).ok_or_else(|| {
            DesktopError::Harness(HarnessError::Agent(String::from(
                "不支持的钩子生命周期事件",
            )))
        })?;

        let editing_id = settings.draft_editing_hook_id().get_untracked();
        let editing_trimmed = editing_id.trim();
        let is_editing = !editing_trimmed.is_empty();
        let prev_scope = parse_hook_scope(&settings.draft_hook_editing_scope().get_untracked());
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
        let guard = self.harness_read();
        let hooks = guard.settings_of(&workspace);
        let existing = hooks.list_hooks().ok().and_then(|list| {
            list.into_iter().find(|r| {
                r.id == lookup_id
                    && (if is_editing {
                        r.scope == prev_scope
                    } else {
                        r.scope == target_scope
                    })
            })
        });
        if existing.as_ref().and_then(HookRule::project_command)
            != seen_hook(
                store,
                lookup_id,
                if is_editing { prev_scope } else { target_scope },
            )
        {
            return Err(DesktopError::Harness(lilia_harness::changed_hook(
                lookup_id,
            )));
        }

        let handler = draft_hook_handler(store, existing.as_ref().map(|rule| &rule.handler));
        let matcher_opt = {
            let m = matcher.trim();
            (!m.is_empty()).then(|| m.to_owned())
        };
        let args = parse_shell_args(&args_text);
        let cwd_raw = settings.draft_hook_cwd().get_untracked();
        let cwd = (!cwd_raw.trim().is_empty())
            .then(|| PathBuf::from(cwd_raw.trim()))
            .or_else(|| existing.and_then(|r| r.cwd));
        let env_raw = settings.draft_hook_env().get_untracked();
        let env = if !env_raw.trim().is_empty() {
            parse_kv_lines(&env_raw, '=')
        } else {
            BTreeMap::new()
        };
        let rule = HookRule {
            id: trimmed_id.to_owned(),
            event: event_enum,
            matcher: matcher_opt,
            matcher_kind,
            handler,
            command: command.trim().to_owned(),
            args,
            timeout_ms,
            enabled: preserved_enabled,
            env,
            cwd,
            scope: target_scope,
        };
        if is_editing {
            hooks.replace_hook(Some(prev_scope), Some(editing_trimmed), target_scope, rule)?;
        } else {
            hooks.upsert_hook(target_scope, rule)?;
        }
        drop(hooks);
        drop(guard);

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
            let key = format!("{}::{}", found.scope, found.id);
            let extra = settings
                .hook_extras()
                .get_untracked()
                .get(&key)
                .cloned()
                .unwrap_or_else(|| HookRuleExtra {
                    matcher_kind: String::from("glob"),
                    timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
                    cwd: String::new(),
                    env_text: String::new(),
                    kind: String::from("command"),
                    url: String::new(),
                    prompt: String::new(),
                });
            settings.draft_editing_hook_id().set(found.id.clone());
            settings.draft_hook_editing_scope().set(found.scope.clone());
            settings.draft_hook_scope().set(found.scope);
            settings.draft_hook_enabled().set(found.enabled);
            settings.draft_hook_id().set(found.id);
            settings.draft_hook_event().set(found.event);
            settings.draft_hook_matcher().set(found.matcher);
            settings.draft_hook_matcher_kind().set(extra.matcher_kind);
            settings
                .draft_hook_command()
                .set(if extra.kind == "command" {
                    found.command
                } else {
                    String::new()
                });
            settings.draft_hook_kind().set(extra.kind);
            settings.draft_hook_url().set(extra.url);
            settings.draft_hook_prompt().set(extra.prompt);
            settings.draft_hook_args().set(found.args_text);
            settings.draft_hook_cwd().set(extra.cwd);
            settings.draft_hook_env().set(extra.env_text);
            settings
                .draft_hook_timeout_ms()
                .set(extra.timeout_ms.max(1).to_string());
            settings.hook_dry_run_summary().set(String::new());
            settings.active_editor().set(SettingsEditor::Hook);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn test_hook_dry_run_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let workspace = self.window_workspace(store)?;
        let id = {
            let raw = settings.draft_hook_id().get_untracked();
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                String::from("preview-hook")
            } else {
                trimmed.to_owned()
            }
        };
        let event =
            HookEvent::parse(&settings.draft_hook_event().get_untracked()).ok_or_else(|| {
                DesktopError::Harness(HarnessError::Agent(String::from(
                    "不支持的钩子生命周期事件",
                )))
            })?;
        let matcher_raw = settings.draft_hook_matcher().get_untracked();
        let matcher = (!matcher_raw.trim().is_empty()).then(|| matcher_raw.trim().to_owned());
        let matcher_kind =
            parse_hook_matcher_kind(&settings.draft_hook_matcher_kind().get_untracked());
        if crate::store::draft_hook_action_missing(store) {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先填写钩子要执行的内容",
            ))));
        }
        let command = settings.draft_hook_command().get_untracked();
        let timeout_ms = parse_positive_timeout_ms(
            &settings.draft_hook_timeout_ms().get_untracked(),
            DEFAULT_HOOK_TIMEOUT_MS,
            "Hook 超时时间",
        )?;
        let args = parse_shell_args(&settings.draft_hook_args().get_untracked());
        let cwd_raw = settings.draft_hook_cwd().get_untracked();
        let cwd = (!cwd_raw.trim().is_empty()).then(|| PathBuf::from(cwd_raw.trim()));
        let env = parse_kv_lines(&settings.draft_hook_env().get_untracked(), '=');
        let scope = parse_hook_scope(&settings.draft_hook_scope().get_untracked());
        let editing_id = settings.draft_editing_hook_id().get_untracked();
        let editing_scope = parse_hook_scope(&settings.draft_hook_editing_scope().get_untracked());
        let existing = self
            .harness_read()
            .settings_of(&workspace)
            .list_hooks()?
            .into_iter()
            .find(|rule| {
                !editing_id.is_empty() && rule.id == editing_id && rule.scope == editing_scope
            });
        let handler = draft_hook_handler(store, existing.as_ref().map(|rule| &rule.handler));
        let rule = HookRule {
            id,
            event,
            matcher,
            matcher_kind,
            handler,
            command: command.trim().to_owned(),
            args,
            timeout_ms,
            enabled: settings.draft_hook_enabled().get_untracked(),
            env,
            cwd,
            scope,
        };
        let sample_tool = settings.draft_hook_test_tool().get_untracked();
        let tool_name = {
            let trimmed = sample_tool.trim();
            if trimmed.is_empty() {
                Some(String::from("terminal.exec"))
            } else {
                Some(trimmed.to_owned())
            }
        };
        let test_input_raw = settings.draft_hook_test_input().get_untracked();
        let tool_input = if test_input_raw.trim().is_empty() {
            None
        } else {
            let parsed = serde_json::from_str::<serde_json::Value>(test_input_raw.trim()).map_err(
                |err| {
                    DesktopError::Harness(HarnessError::Agent(format!(
                        "Hook 样例输入 JSON 格式错误：{err}"
                    )))
                },
            )?;
            Some(parsed)
        };
        let payload = HookPayload {
            event,
            session_id: Some(String::from("dry-run-session")),
            turn_id: Some(String::from("dry-run-turn")),
            tool_name,
            tool_input,
            tool_output: None,
            workspace_root: workspace
                .directory
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata: serde_json::Value::Null,
        };
        let execute = settings.draft_hook_test_execute().get_untracked();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .settings_of(&workspace)
                    .test_hook_dry_run(&rule, &payload, execute);
                drop(guard);
                let msg = match res {
                    Ok(result) => SettingsMsg::HookDryRunCompleted {
                        ok: result.valid && result.matched,
                        matched: result.matched,
                        summary: format_hook_dry_run_summary(&result),
                        error: None,
                    },
                    Err(err) => SettingsMsg::HookDryRunCompleted {
                        ok: false,
                        matched: false,
                        summary: String::new(),
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let guard = self.harness_read();
        let result = guard
            .settings_of(&workspace)
            .test_hook_dry_run(&rule, &payload, execute)?;
        drop(guard);

        let summary = format_hook_dry_run_summary(&result);
        settings
            .hook_dry_run_ok()
            .set(result.valid && result.matched);
        settings.hook_dry_run_summary().set(summary);
        self.show_toast(
            store,
            if result.matched { "success" } else { "info" },
            if result.matched {
                "Hook 测试命中"
            } else {
                "Hook 测试未命中当前样例工具"
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn import_claude_settings_hooks_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let workspace = self.window_workspace(store)?;
        let scope = parse_hook_scope(&settings.draft_hook_scope().get_untracked());
        let custom_path = settings.draft_hook_import_path().get_untracked();
        let path = if !custom_path.trim().is_empty() {
            PathBuf::from(custom_path.trim())
        } else {
            default_claude_settings_hooks_path(scope, workspace.directory.as_deref()).ok_or_else(
                || {
                    DesktopError::Harness(HarnessError::Agent(String::from(
                        "无法定位 .claude/settings.json，请手动输入文件路径",
                    )))
                },
            )?
        };
        if !path.exists() {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "未找到配置文件：{}",
                path.display()
            ))));
        }
        let guard = self.harness_read();
        let imported = guard.import_claude_settings_hooks(&path, scope)?;
        let count = imported.len();
        guard.settings_of(&workspace).add_hooks(scope, imported)?;
        drop(guard);
        self.sync_extensions_config(store)?;
        self.refresh_project_commands(store);
        self.show_toast(
            store,
            if count > 0 { "success" } else { "info" },
            if count > 0 {
                format!("已导入 {count} 条 .claude/settings.json Hook 规则")
            } else {
                String::from("配置文件中未发现可导入的 Hook 规则")
            },
        );
        cx.flush_reactive()?;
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
        let workspace = self.window_workspace(store)?;
        let hook_scope = parse_hook_scope(scope);
        let seen = seen_hook(store, id, hook_scope);
        let updated = self
            .harness_read()
            .settings_of(&workspace)
            .set_hook_enabled(hook_scope, id, enabled, seen.as_ref());
        self.sync_extensions_config(store)?;
        updated?;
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
        let workspace = self.window_workspace(store)?;
        self.harness_read()
            .settings_of(&workspace)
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

    pub(super) fn reset_skill_form(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings.draft_editing_skill_name().set(String::new());
        settings
            .draft_editing_skill_scope()
            .set(String::from("global"));
        settings.draft_skill_scope().set(String::from("global"));
        settings.draft_skill_name().set(String::new());
        settings.draft_skill_description().set(String::new());
        settings.draft_skill_body().set(String::new());
        settings.active_editor().set(SettingsEditor::None);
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
        let workspace = self.use_window_workspace(store)?;
        let name = settings.draft_skill_name().get_untracked();
        let trimmed_name = name.trim().to_owned();
        let desc = settings.draft_skill_description().get_untracked();
        let body = settings.draft_skill_body().get_untracked();
        let editing_name = settings.draft_editing_skill_name().get_untracked();
        let editing_trimmed = editing_name.trim().to_owned();
        let is_editing = !editing_trimmed.is_empty();
        let old_scope = if settings
            .draft_editing_skill_scope()
            .get_untracked()
            .eq_ignore_ascii_case("workspace")
        {
            SkillScope::Workspace
        } else {
            SkillScope::Global
        };
        let is_workspace = settings
            .draft_skill_scope()
            .get_untracked()
            .eq_ignore_ascii_case("workspace");
        let new_scope = if is_workspace {
            SkillScope::Workspace
        } else {
            SkillScope::Global
        };

        {
            let guard = self.harness_read();
            let old_source_path = if is_editing {
                guard
                    .discover_skills_with_report()
                    .ok()
                    .and_then(|report| {
                        report
                            .all_skills
                            .into_iter()
                            .find(|s| s.name == editing_trimmed && s.scope == old_scope)
                    })
                    .map(|s| s.path)
            } else {
                None
            };
            let target_skill_path = match new_scope {
                SkillScope::Global => Some(
                    guard
                        .paths()
                        .home()
                        .join("skills")
                        .join(&trimmed_name)
                        .join("SKILL.md"),
                ),
                SkillScope::Workspace => workspace.project.as_ref().map(|w| {
                    w.join(".lilia")
                        .join("skills")
                        .join(&trimmed_name)
                        .join("SKILL.md")
                }),
            };
            if let (Some(src), Some(dst)) = (old_source_path.as_ref(), target_skill_path.as_ref())
                && src != dst
                && src.exists()
                && !dst.exists()
                && let Some(parent) = dst.parent()
            {
                let _ = std::fs::create_dir_all(parent);
                let _ = std::fs::copy(src, dst);
            }
            if is_workspace {
                guard.create_workspace_skill(&trimmed_name, &desc, &body)?;
            } else {
                guard.create_global_skill(&trimmed_name, &desc, &body)?;
            }
            if is_editing && (editing_trimmed != trimmed_name || old_scope != new_scope) {
                match old_scope {
                    SkillScope::Global => {
                        let _ = guard.delete_global_skill(&editing_trimmed);
                    }
                    SkillScope::Workspace => {
                        let _ = guard.delete_workspace_skill(&editing_trimmed);
                    }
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
        self.use_window_workspace(store)?;
        let guard = self.harness_read();
        let skills = guard.discover_skills_with_report()?.all_skills;
        drop(guard);
        let want_scope = parse_skill_scope_opt(source);
        let found = skills
            .into_iter()
            .find(|s| s.name == name && want_scope.is_none_or(|scope| s.scope == scope));
        let Some(skill) = found else {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "未找到可编辑的技能 `/{name}`"
            ))));
        };
        let scope_str = match skill.scope {
            SkillScope::Global => String::from("global"),
            SkillScope::Workspace => String::from("workspace"),
        };
        settings.draft_editing_skill_name().set(skill.name.clone());
        settings.draft_editing_skill_scope().set(scope_str.clone());
        settings.draft_skill_scope().set(scope_str);
        settings.draft_skill_name().set(skill.name);
        settings.draft_skill_description().set(skill.description);
        settings.draft_skill_body().set(skill.body);
        settings.active_editor().set(SettingsEditor::Skill);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_skill_enabled_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        name: &str,
        enabled: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.use_window_workspace(store)?;
        let guard = self.harness_read();
        guard.set_skill_enabled(name, enabled)?;
        drop(guard);
        self.sync_skills_from_report(store);
        self.show_toast(
            store,
            "info",
            if enabled {
                format!("已启用技能 `/{name}`")
            } else {
                format!("已停用技能 `/{name}`")
            },
        );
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
        self.use_window_workspace(store)?;
        let guard = self.harness_read();
        let skills = guard.discover_skills_with_report()?.all_skills;
        drop(guard);

        let want_scope = parse_skill_scope_opt(source);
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

    pub fn oauth_login_mcp_server(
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
        let name_trimmed = name.trim().to_owned();
        if name_trimmed.is_empty() {
            return Ok(());
        }
        let parsed_scope = parse_mcp_scope(scope);
        let workspace = self.window_workspace(store)?;
        let seen = seen_server(store, &name_trimmed, parsed_scope);
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.show_toast(
                store,
                "info",
                format!("正在打开浏览器进行 `{name_trimmed}` 的 OAuth 授权登录..."),
            );
            let _ = self.sync_window_toast(window_id, cx);
            let _ = cx.flush_reactive();
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let cfg_opt = {
                    let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                    guard
                        .settings_of(&workspace)
                        .list_mcp_server_configs()
                        .ok()
                        .and_then(|list| {
                            list.into_iter()
                                .find(|s| s.scope == parsed_scope && s.name == name_trimmed)
                        })
                };
                let outcome = match cfg_opt {
                    None => Err(format!("未找到 MCP 服务 `{name_trimmed}`")),
                    Some(cfg) if cfg.project_command() != seen => {
                        Err(changed_server(&name_trimmed).to_string())
                    }
                    Some(mut cfg) => {
                        let credentials = harness
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .settings_of(&workspace)
                            .credentials(&cfg);
                        lilia_harness::sign_in(&mut cfg, &credentials, SIGN_IN_WAIT, |url| {
                            lilia_platform::launcher::open_external(url)
                                .map_err(|err| lilia_harness::McpError::Transport(err.to_string()))
                        })
                        .map_err(|err| err.to_string())
                        .and_then(|()| {
                            harness
                                .read()
                                .unwrap_or_else(|e| e.into_inner())
                                .settings_of(&workspace)
                                .use_sign_in(cfg)
                                .map_err(|err| err.to_string())
                        })
                    }
                };
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let rows = collect_mcp_server_rows(&guard, &workspace);
                let (extras, elicitations) =
                    collect_mcp_extras_and_elicitations(&guard, &workspace);
                drop(guard);
                dispatch_ctx.dispatch(
                    SettingsMsg::McpExtrasSynced {
                        extras,
                        elicitations,
                    }
                    .into(),
                );
                let toast = match outcome {
                    Ok(status) if status.connected => Some((
                        "success",
                        format!("已完成 `{name_trimmed}` OAuth 授权并重新连接"),
                    )),
                    Ok(_) => Some(("success", format!("已完成 `{name_trimmed}` OAuth 授权登录"))),
                    Err(err) => Some(("error", format!("OAuth 授权失败：{err}"))),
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
        let guard = self.harness_read();
        let mut cfg = guard
            .settings_of(&workspace)
            .list_mcp_server_configs()
            .ok()
            .and_then(|list| {
                list.into_iter()
                    .find(|s| s.scope == parsed_scope && s.name == name_trimmed)
            })
            .ok_or_else(|| {
                DesktopError::Harness(HarnessError::Agent(format!(
                    "未找到 MCP 服务 `{name_trimmed}`"
                )))
            })?;
        check_seen(&name_trimmed, Some(&cfg), seen.as_ref())?;
        let directory = guard.settings_of(&workspace);
        let credentials = directory.credentials(&cfg);
        lilia_harness::sign_in(&mut cfg, &credentials, SIGN_IN_WAIT, |url| {
            lilia_platform::launcher::open_external(url)
                .map_err(|err| lilia_harness::McpError::Transport(err.to_string()))
        })
        .map_err(HarnessError::from)?;
        directory.use_sign_in(cfg)?;
        drop(directory);
        let rows = collect_mcp_server_rows(&guard, &workspace);
        let (extras, elicitations) = collect_mcp_extras_and_elicitations(&guard, &workspace);
        drop(guard);
        store.settings().mcp_servers().set(rows);
        store.settings().mcp_extras().set(extras);
        store.settings().mcp_elicitations().set(elicitations);
        self.show_toast(
            store,
            "success",
            format!("已完成 `{name_trimmed}` OAuth 授权登录"),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn reconnect_mcp_server(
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
        let name_trimmed = name.trim().to_owned();
        if name_trimmed.is_empty() {
            return Ok(());
        }
        let workspace = self.window_workspace(store)?;
        let scope = parse_mcp_scope(scope);
        let seen = seen_server(store, &name_trimmed, scope);
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = guard.settings_of(&workspace).connect_mcp_server(
                    scope,
                    &name_trimmed,
                    seen.as_ref(),
                );
                let rows = collect_mcp_server_rows(&guard, &workspace);
                let (extras, elicitations) =
                    collect_mcp_extras_and_elicitations(&guard, &workspace);
                drop(guard);
                dispatch_ctx.dispatch(
                    SettingsMsg::McpExtrasSynced {
                        extras,
                        elicitations,
                    }
                    .into(),
                );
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
        let guard = self.harness_read();
        let outcome =
            guard
                .settings_of(&workspace)
                .connect_mcp_server(scope, &name_trimmed, seen.as_ref());
        let rows = collect_mcp_server_rows(&guard, &workspace);
        let (extras, elicitations) = collect_mcp_extras_and_elicitations(&guard, &workspace);
        drop(guard);
        store.settings().mcp_servers().set(rows);
        store.settings().mcp_extras().set(extras);
        store.settings().mcp_elicitations().set(elicitations);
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
        let settings = session.store.settings();
        let scope_hint = if settings.pending_delete_skill_name().get_untracked() == name {
            settings.pending_delete_skill_scope().get_untracked()
        } else {
            String::from("global")
        };
        settings.pending_delete_skill_name().set(String::new());
        settings.pending_delete_skill_scope().set(String::new());
        self.delete_skill_in_scope_action(window_id, cx, name, &scope_hint)
    }

    pub fn delete_skill_in_scope_action(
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
        self.use_window_workspace(store)?;
        let target_scope = parse_skill_scope_opt(source).unwrap_or(SkillScope::Global);
        let guard = self.harness_read();
        let (removed, label) = match target_scope {
            SkillScope::Workspace => (guard.delete_workspace_skill(name)?, "工作区"),
            SkillScope::Global => (guard.delete_global_skill(name)?, "全局"),
        };
        drop(guard);
        if store.settings().draft_editing_skill_name().get_untracked() == name
            && (store.settings().draft_editing_skill_scope().get_untracked()
                == match target_scope {
                    SkillScope::Global => "global",
                    SkillScope::Workspace => "workspace",
                })
        {
            Self::reset_skill_form(store);
        }
        self.sync_extensions_config(store)?;
        self.show_toast(
            store,
            "info",
            if removed {
                format!("已删除{label}技能 `/{name}`")
            } else {
                format!("未在{label}目录找到可删除的技能 `/{name}`")
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn import_claude_desktop_mcp_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let workspace = self.window_workspace(store)?;
        let scope = parse_mcp_scope(&settings.draft_mcp_scope().get_untracked());
        let custom_path = settings.draft_mcp_import_path().get_untracked();
        let path = if !custom_path.trim().is_empty() {
            PathBuf::from(custom_path.trim())
        } else {
            default_claude_desktop_config_path().ok_or_else(|| {
                DesktopError::Harness(HarnessError::Agent(String::from(
                    "无法定位 Claude Desktop 配置文件路径，请手动输入路径",
                )))
            })?
        };
        if !path.exists() {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "未找到 Claude Desktop 配置文件：{}",
                path.display()
            ))));
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let imported = guard
                    .settings_of(&workspace)
                    .import_claude_desktop_mcp_config(&path, scope);
                let rows = collect_mcp_server_rows(&guard, &workspace);
                let (extras, elicitations) =
                    collect_mcp_extras_and_elicitations(&guard, &workspace);
                let introspection = guard.inspect_runtime().ok();
                drop(guard);
                let msg = match imported {
                    Ok((report, statuses)) => {
                        let connected_count = statuses.iter().filter(|s| s.connected).count();
                        let failed: Vec<String> = statuses
                            .iter()
                            .filter(|s| !s.connected)
                            .map(|s| {
                                format!(
                                    "{}({})",
                                    s.name,
                                    s.last_error.as_deref().unwrap_or("未连接")
                                )
                            })
                            .collect();
                        let mut summary_parts = vec![format!(
                            "已导入 {} 个 MCP 服务（已连接 {} 个）",
                            report.imported.len(),
                            connected_count
                        )];
                        if !report.skipped.is_empty() {
                            summary_parts.push(format!("跳过 {} 个", report.skipped.len()));
                        }
                        if !failed.is_empty() {
                            summary_parts.push(format!("连接失败：{}", failed.join("、")));
                        }
                        if !report.warnings.is_empty() {
                            summary_parts.push(format!("提示 {} 条", report.warnings.len()));
                        }
                        SettingsMsg::ClaudeDesktopMcpImported {
                            rows,
                            extras,
                            elicitations,
                            introspection,
                            count: report.imported.len(),
                            diagnostics: Some(summary_parts.join("；")),
                            error: None,
                        }
                    }
                    Err(err) => SettingsMsg::ClaudeDesktopMcpImported {
                        rows,
                        extras,
                        elicitations,
                        introspection,
                        count: 0,
                        diagnostics: None,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let guard = self.harness_read();
        let (report, statuses) = guard
            .settings_of(&workspace)
            .import_claude_desktop_mcp_config(&path, scope)?;
        let count = report.imported.len();
        let connected_count = statuses.iter().filter(|s| s.connected).count();
        drop(guard);
        self.sync_extensions_config(store)?;
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(
            store,
            if count > 0 { "success" } else { "info" },
            if count > 0 {
                format!(
                    "已从 Claude Desktop 导入 {count} 个 MCP 服务（已连接 {connected_count} 个）"
                )
            } else {
                String::from("Claude Desktop 配置中未发现可导入的 MCP 服务")
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn respond_mcp_elicitation_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        key: &str,
        server_name: &str,
        request_id_json: &str,
        action: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let workspace = self.window_workspace(store)?;
        let settings = store.settings();
        let request_id: serde_json::Value =
            serde_json::from_str(request_id_json).map_err(|err| {
                DesktopError::Harness(HarnessError::Agent(format!("无效的 MCP 请求标识：{err}")))
            })?;
        let raw_input = settings
            .mcp_elicitation_inputs()
            .get_untracked()
            .get(key)
            .cloned()
            .unwrap_or_default();
        let field_map = settings
            .mcp_elicitation_field_values()
            .get_untracked()
            .get(key)
            .cloned()
            .unwrap_or_default();
        let Some(row) = settings
            .mcp_elicitations()
            .get_untracked()
            .into_iter()
            .find(|row| row.key == key)
        else {
            return Ok(());
        };
        let directory = row.directory;
        let row_fields = row.fields;
        let content = if action == "accept" {
            if !row_fields.is_empty() {
                let mut obj = serde_json::Map::new();
                for field in &row_fields {
                    let raw = field_map
                        .get(&field.name)
                        .map(String::as_str)
                        .unwrap_or(field.default_value.as_str())
                        .trim();
                    if raw.is_empty() {
                        if field.required {
                            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                                "必填字段 `{}` 不能为空",
                                field.title
                            ))));
                        }
                        continue;
                    }
                    let parsed = match field.field_type.as_str() {
                        "boolean" => {
                            let flag = match raw {
                                "true" | "1" | "是" => true,
                                "false" | "0" | "否" => false,
                                _ => {
                                    return Err(DesktopError::Harness(HarnessError::Agent(
                                        format!("字段 `{}` 必须为布尔值", field.title),
                                    )));
                                }
                            };
                            serde_json::Value::Bool(flag)
                        }
                        "integer" => {
                            let v = raw.parse::<i64>().map_err(|_| {
                                DesktopError::Harness(HarnessError::Agent(format!(
                                    "字段 `{}` 必须为整数",
                                    field.title
                                )))
                            })?;
                            serde_json::Value::Number(v.into())
                        }
                        "number" => {
                            let f = raw.parse::<f64>().map_err(|_| {
                                DesktopError::Harness(HarnessError::Agent(format!(
                                    "字段 `{}` 必须为数字",
                                    field.title
                                )))
                            })?;
                            let num = serde_json::Number::from_f64(f).ok_or_else(|| {
                                DesktopError::Harness(HarnessError::Agent(format!(
                                    "字段 `{}` 数字无效",
                                    field.title
                                )))
                            })?;
                            serde_json::Value::Number(num)
                        }
                        _ => serde_json::Value::String(raw.to_owned()),
                    };
                    obj.insert(field.name.clone(), parsed);
                }
                (!obj.is_empty()).then_some(serde_json::Value::Object(obj))
            } else if !raw_input.trim().is_empty() {
                let trimmed = raw_input.trim();
                if trimmed.starts_with('{') {
                    let val: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
                        DesktopError::Harness(HarnessError::Agent(format!(
                            "回复内容 JSON 格式错误：{err}"
                        )))
                    })?;
                    Some(val)
                } else {
                    Some(serde_json::json!({ "value": trimmed }))
                }
            } else {
                None
            }
        } else {
            None
        };
        settings.mcp_elicitations().update(|list| {
            list.retain(|row| row.key != key);
        });
        settings.mcp_elicitation_inputs().update(|m| {
            m.remove(key);
        });
        settings.mcp_elicitation_field_values().update(|m| {
            m.remove(key);
        });
        cx.flush_reactive()?;

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let key_owned = key.to_owned();
            let server_owned = server_name.to_owned();
            let action_owned = action.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard.respond_mcp_elicitation(
                    directory.as_deref(),
                    &server_owned,
                    request_id,
                    &action_owned,
                    content,
                );
                let (extras, elicitations) =
                    collect_mcp_extras_and_elicitations(&guard, &workspace);
                drop(guard);
                dispatch_ctx.dispatch(
                    SettingsMsg::McpElicitationResponded {
                        key: key_owned,
                        server_name: server_owned,
                        action: action_owned,
                        extras,
                        elicitations,
                        error: res.err().map(|e| e.to_string()),
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let guard = self.harness_read();
        guard.respond_mcp_elicitation(
            directory.as_deref(),
            server_name,
            request_id,
            action,
            content,
        )?;
        let (extras, elicitations) = collect_mcp_extras_and_elicitations(&guard, &workspace);
        drop(guard);
        settings.mcp_extras().set(extras);
        settings.mcp_elicitations().set(elicitations);
        self.show_toast(
            store,
            "info",
            match action {
                "accept" => format!("已响应 MCP 服务 `{server_name}` 的请求"),
                "decline" => format!("已拒绝 MCP 服务 `{server_name}` 的请求"),
                _ => format!("已取消 MCP 服务 `{server_name}` 的请求"),
            },
        );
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
            .composer()
            .draft_prompt()
            .set(format!("/{name} "));
        self.select_tab(window_id, cx, WorkbenchTab::Conversation)?;
        Ok(())
    }

    pub(in crate::app) fn reset_mcp_form_fields(store: Store<WorkbenchStore>) {
        Self::reset_mcp_form(store);
    }
}

pub(in crate::app) fn collect_mcp_server_rows(
    harness: &LiliaHarnessRuntime,
    workspace: &WindowWorkspace,
) -> Vec<McpServerRow> {
    let directory = harness.settings_of(workspace);
    let live_statuses = directory.list_mcp_servers().unwrap_or_default();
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

    let Ok(configs) = directory.list_mcp_server_configs() else {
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
            let shown = cfg.project_command();
            let allowed = directory.server_is_allowed(&cfg);
            let has_auth_token = directory.has_auth_token(&cfg);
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
                        has_auth_token,
                        connected,
                        allowed,
                        tool_names,
                        last_error,
                        shown,
                    }
                }
                McpTransportConfig::Http { url, .. } => McpServerRow {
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
                    has_auth_token,
                    connected,
                    allowed,
                    tool_names,
                    last_error,
                    shown,
                },
            }
        })
        .collect()
}

/// What the settings show of a server of the project.
fn seen_server(
    store: Store<WorkbenchStore>,
    name: &str,
    scope: McpConfigScope,
) -> Option<ProjectCommand> {
    let rows = store.settings().mcp_servers().get_untracked();
    rows.into_iter()
        .find(|row| row.name == name && parse_mcp_scope(&row.scope) == scope)
        .and_then(|row| row.shown)
}

fn seen_hook(store: Store<WorkbenchStore>, id: &str, scope: HookScope) -> Option<ProjectCommand> {
    let rows = store.settings().hook_rules().get_untracked();
    rows.into_iter()
        .find(|row| row.id == id && parse_hook_scope(&row.scope) == scope)
        .and_then(|row| row.shown)
}

fn changed_server(name: &str) -> HarnessError {
    HarnessError::from(lilia_harness::McpError::ServerChanged(name.to_owned()))
}

/// Saving and signing in keep parts of the configuration as it `is`, which allows them too.
fn check_seen(
    name: &str,
    is: Option<&McpServerConfig>,
    seen: Option<&ProjectCommand>,
) -> Result<(), HarnessError> {
    if is.and_then(McpServerConfig::project_command).as_ref() == seen {
        Ok(())
    } else {
        Err(changed_server(name))
    }
}

fn uninstall_plugin_blocking(harness: &LiliaHarnessRuntime, trimmed: &str) -> Result<(), String> {
    match harness.delete_user_plugin(trimmed) {
        Ok(_) => return Ok(()),
        Err(err) => {
            // Fall back to explicit scope + sandbox cleanup if plugin metadata was invalid/unregistered.
            let plugins_root = harness.plugins_dir();
            let target_dir = plugins_root.join(trimmed);
            if !target_dir.exists() {
                return Err(format!("卸载扩展失败：{}", err.user_message()));
            }
        }
    }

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
    auth_header_opt: Option<String>,
    auth_scheme_opt: Option<String>,
    timeout_ms: u64,
    oauth_draft: &McpOAuthDraft,
    existing: Option<&McpServerConfig>,
) -> McpServerConfig {
    let oauth = if oauth_draft.client_id.trim().is_empty() {
        None
    } else {
        let prev_oauth = existing.and_then(|e| e.oauth.as_ref());
        Some(McpOAuthConfig {
            client_id: oauth_draft.client_id.trim().to_owned(),
            auth_url: (!oauth_draft.auth_url.trim().is_empty())
                .then(|| oauth_draft.auth_url.trim().to_owned()),
            token_url: (!oauth_draft.token_url.trim().is_empty())
                .then(|| oauth_draft.token_url.trim().to_owned()),
            scopes: oauth_draft
                .scopes
                .split(|c: char| c.is_whitespace() || c == ',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            use_pkce: prev_oauth.map(|o| o.use_pkce).unwrap_or(true),
            redirect_uri: prev_oauth.and_then(|o| o.redirect_uri.clone()),
            token_credential_key: prev_oauth.and_then(|o| o.token_credential_key.clone()),
            refresh_credential_key: prev_oauth.and_then(|o| o.refresh_credential_key.clone()),
            expires_at_unix_ms: prev_oauth.and_then(|o| o.expires_at_unix_ms),
        })
    };
    let source_path = existing.and_then(|e| e.source_path.clone());
    if is_remote {
        let mut base = McpServerConfig::http(trimmed_name, url);
        base.legacy_sse = is_sse;
        base.timeout_ms = timeout_ms;
        base.oauth = oauth;
        base.source_path = source_path;
        if let McpTransportConfig::Http {
            auth_credential_key,
            headers: target_headers,
            auth_header,
            auth_scheme,
            ..
        } = &mut base.transport
        {
            *target_headers = headers;
            *auth_header = auth_header_opt;
            *auth_scheme = auth_scheme_opt;
            if let Some(McpTransportConfig::Http {
                auth_credential_key: prev_key,
                ..
            }) = existing.map(|e| &e.transport)
            {
                *auth_credential_key = prev_key.clone();
            }
        }
        base
    } else {
        let mut base = McpServerConfig::stdio(trimmed_name, command, args);
        base.timeout_ms = timeout_ms;
        base.source_path = source_path;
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

struct McpOAuthDraft {
    client_id: String,
    auth_url: String,
    token_url: String,
    scopes: String,
}

pub(in crate::app) fn collect_mcp_extras_and_elicitations(
    harness: &LiliaHarnessRuntime,
    workspace: &WindowWorkspace,
) -> (BTreeMap<String, McpServerExtra>, Vec<McpElicitationRow>) {
    let directory = harness.settings_of(workspace);
    let live_statuses = directory.list_mcp_servers().unwrap_or_default();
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

    let mut extras = BTreeMap::new();
    if let Ok(configs) = directory.list_mcp_server_configs() {
        for cfg in configs {
            let scope = match cfg.scope {
                McpConfigScope::Global => "global",
                McpConfigScope::Project => "project",
            };
            let key = format!("{scope}::{}", cfg.name);
            let live = status_by_scope_name
                .get(&(scope, cfg.name.as_str()))
                .or_else(|| status_by_name.get(cfg.name.as_str()))
                .copied();
            let (auth_header, auth_scheme) = match cfg.transport {
                McpTransportConfig::Http {
                    auth_header,
                    auth_scheme,
                    ..
                } => (
                    auth_header.unwrap_or_default(),
                    auth_scheme.unwrap_or_default(),
                ),
                McpTransportConfig::Stdio { .. } => (String::new(), String::new()),
            };
            let resource_tags = live
                .map(|s| {
                    s.resources
                        .iter()
                        .map(|r| {
                            if r.name.trim().is_empty() {
                                r.uri.clone()
                            } else {
                                format!("{} ({})", r.name, r.uri)
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let prompt_tags = live
                .map(|s| s.prompts.iter().map(|p| p.name.clone()).collect())
                .unwrap_or_default();
            let resource_items = live
                .map(|s| {
                    s.resources
                        .iter()
                        .map(|r| (r.uri.clone(), r.name.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let prompt_items = live
                .map(|s| {
                    s.prompts
                        .iter()
                        .map(|p| (p.name.clone(), p.description.clone().unwrap_or_default()))
                        .collect()
                })
                .unwrap_or_default();
            extras.insert(
                key,
                McpServerExtra {
                    resource_count: live.map(|s| s.resource_count).unwrap_or(0),
                    prompt_count: live.map(|s| s.prompt_count).unwrap_or(0),
                    resource_tags,
                    prompt_tags,
                    resource_items,
                    prompt_items,
                    stderr_tail: live.map(|s| s.stderr_tail.clone()).unwrap_or_default(),
                    timeout_ms: cfg.timeout_ms,
                    auth_header,
                    auth_scheme,
                    has_oauth: cfg.oauth.is_some(),
                },
            );
        }
    }

    let elicitations = collect_mcp_elicitation_rows(harness);

    (extras, elicitations)
}

pub(in crate::app) fn collect_mcp_elicitation_rows(
    harness: &LiliaHarnessRuntime,
) -> Vec<McpElicitationRow> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    harness
        .pending_mcp_elicitations()
        .into_iter()
        .map(|req| {
            let mut conversations: Vec<String> = harness
                .mcp_elicitation_conversations(&req)
                .iter()
                .map(|conversation| conversation.as_str().to_owned())
                .collect();
            conversations.sort();
            let server_name = req
                .server_name
                .unwrap_or_else(|| String::from("mcp-server"));
            let request_id_json =
                serde_json::to_string(&req.id).unwrap_or_else(|_| String::from("null"));
            let directory = req.directory;
            let key = format!(
                "{}::{server_name}::{request_id_json}",
                directory
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default()
            );
            let message = req
                .message
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| String::from("MCP 服务请求输入或确认"));
            let fields = req
                .requested_schema
                .as_ref()
                .map(parse_elicitation_schema_fields)
                .unwrap_or_default();
            let schema_preview = req
                .requested_schema
                .as_ref()
                .and_then(|v| serde_json::to_string_pretty(v).ok())
                .unwrap_or_default();
            McpElicitationRow {
                directory,
                key,
                server_name,
                request_id_json,
                message,
                schema_preview,
                fields,
                conversations,
                received_at_ms: now_ms,
            }
        })
        .collect()
}

fn parse_elicitation_schema_fields(schema: &serde_json::Value) -> Vec<McpElicitationFieldRow> {
    let Some(props) = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };
    let required_names: std::collections::HashSet<&str> = schema
        .get("required")
        .and_then(serde_json::Value::as_array)
        .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    props
        .iter()
        .map(|(name, spec)| {
            let field_type = spec
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("string")
                .to_owned();
            let title = spec
                .get("title")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(name.as_str())
                .to_owned();
            let description = spec
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            let enum_options = spec
                .get("enum")
                .and_then(serde_json::Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| match v {
                            serde_json::Value::String(s) => Some(s.clone()),
                            serde_json::Value::Number(n) => Some(n.to_string()),
                            serde_json::Value::Bool(b) => Some(b.to_string()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let default_value = spec
                .get("default")
                .map(|v| match v {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Bool(b) => b.to_string(),
                    serde_json::Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            McpElicitationFieldRow {
                name: name.clone(),
                title,
                field_type,
                description,
                required: required_names.contains(name.as_str()),
                enum_options,
                default_value,
            }
        })
        .collect()
}

fn format_hook_dry_run_summary(result: &lilia_harness::HookDryRunResult) -> String {
    let match_label = if result.matched {
        "命中"
    } else {
        "未命中"
    };
    let exec_label = if result.executed {
        let decision_str = result
            .decision
            .map(|d| format!("{d:?}"))
            .unwrap_or_else(|| String::from("None"));
        format!(
            " · 已执行（决策: {decision_str}, {}ms）",
            result.duration_ms
        )
    } else {
        String::from(" · 仅匹配校验（未执行命令）")
    };
    let reason_part = result
        .reason
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!(" · 说明：{s}"))
        .unwrap_or_default();
    let stderr_part = if result.stderr.trim().is_empty() {
        String::new()
    } else {
        format!(" · stderr: {}", result.stderr.trim())
    };
    format!(
        "规则 `{}` {}{} · 命令：`{}`{}{}",
        result.hook_id, match_label, exec_label, result.command_preview, reason_part, stderr_part
    )
}

fn skill_detail_row_from_descriptor(skill: &SkillDescriptor) -> SkillDetailRow {
    SkillDetailRow {
        name: skill.name.clone(),
        description: skill.description.clone(),
        source: match skill.scope {
            SkillScope::Global => String::from("全局"),
            SkillScope::Workspace => String::from("工作区"),
        },
        path: skill.path.to_string_lossy().into_owned(),
        enabled: skill.enabled,
        allowed_tools_text: skill.allowed_tools.join(", "),
    }
}

fn parse_skill_scope_opt(source: &str) -> Option<SkillScope> {
    match source.trim() {
        "工作区" | "项目" | "workspace" => Some(SkillScope::Workspace),
        "全局" | "global" => Some(SkillScope::Global),
        _ => None,
    }
}

fn parse_hook_matcher_kind(raw: &str) -> HookMatcherKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "exact" => HookMatcherKind::Exact,
        "regex" => HookMatcherKind::Regex,
        _ => HookMatcherKind::Glob,
    }
}

fn parse_positive_timeout_ms(raw: &str, default_ms: u64, label: &str) -> Result<u64, DesktopError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default_ms);
    }
    trimmed
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "{label}必须为大于 0 的整数毫秒"
            )))
        })
}

pub fn default_claude_desktop_config_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|dir| {
            PathBuf::from(dir)
                .join("Claude")
                .join("claude_desktop_config.json")
        })
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|dir| {
            PathBuf::from(dir)
                .join("Library")
                .join("Application Support")
                .join("Claude")
                .join("claude_desktop_config.json")
        })
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|dir| dir.join("Claude").join("claude_desktop_config.json"))
    }
}

fn default_claude_settings_hooks_path(
    scope: HookScope,
    workspace: Option<&Path>,
) -> Option<PathBuf> {
    match scope {
        HookScope::Project => workspace.map(|w| w.join(".claude").join("settings.json")),
        HookScope::Global => std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(|h| PathBuf::from(h).join(".claude").join("settings.json")),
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
