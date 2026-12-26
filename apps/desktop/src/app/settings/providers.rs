use std::collections::BTreeMap;

use lilia_contracts::ConversationId;
use lilia_harness::{
    DEFAULT_AGENT_LABEL, DiscoveredProviderModel, HarnessError, LiliaHarnessRuntime, LiliaMode,
    LiliaModelLimits, LiliaPermissionMode, LiliaProfileSpec, LiliaProviderProfile,
    NamedCustomProfile, PermissionRule, PermissionRuleAction, ProviderConnectionTestResult,
    WebSearchConfig, WebSearchProviderKind, agent_labels, default_credential_key_for_provider,
    delete_search_api_key, list_provider_models_with_metadata, test_provider_connection,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{DesktopMessage, ProvidersSyncPayload, SettingsMsg};
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, CustomProfileExtra, CustomProfileRow,
    DraftProviderModelRow, PermissionRuleRow, ProviderDraftSnapshot, ProviderTestStatus,
    SettingsEditor, SettingsStoreStoreFields, ShellStoreStoreFields, WebSearchSettingsState,
    WorkbenchStore, WorkbenchStoreStoreFields, agent_label, cents_text,
    detected_env_rows_from_harness, mode_label_zh, parse_cost_limit_cents,
    permission_mode_label_zh, provider_draft_snapshot, provider_rows_from_profiles,
};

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
        let settings = store.settings();
        let id = settings.draft_provider_id().get_untracked();
        let trimmed_id = id.trim().to_owned();
        if trimmed_id.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入模型服务标识",
            ))));
        }
        let label_raw = settings.draft_provider_label().get_untracked();
        let trimmed_label = if label_raw.trim().is_empty() {
            trimmed_id.clone()
        } else {
            label_raw.trim().to_owned()
        };
        let protocol_family = settings.draft_protocol_family().get_untracked();
        let endpoint = settings.draft_endpoint().get_untracked();
        let trimmed_endpoint = endpoint.trim();
        if !(trimmed_endpoint.starts_with("http://") || trimmed_endpoint.starts_with("https://")) {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "接口地址必须以 http:// 或 https:// 开头",
            ))));
        }
        let rows = settings.draft_provider_model_rows().get_untracked();
        let (model_owned, models) = resolve_enabled_models(&rows)?;
        let model_limits = collect_model_limits(&rows)?;
        let api_key = settings.draft_api_key().get_untracked();
        let trimmed_api_key = api_key.trim();
        let editing_id = settings.editing_provider_id().get_untracked();
        let editing_trimmed = editing_id.trim().to_owned();
        let is_default = settings.draft_provider_is_default().get_untracked();
        let protocol_owned = if protocol_family.trim().is_empty() {
            String::from("openai.chat-completions")
        } else {
            protocol_family.trim().to_owned()
        };
        let endpoint_owned = endpoint.trim().to_owned();
        let api_key_owned = trimmed_api_key.to_owned();
        let proxy_raw = settings.draft_provider_proxy_url().get_untracked();
        let proxy_url = (!proxy_raw.trim().is_empty()).then(|| proxy_raw.trim().to_owned());
        let custom_headers =
            parse_custom_headers(&settings.draft_provider_custom_headers().get_untracked());

        let fallback_raw = settings.draft_provider_fallback_id().get_untracked();
        let fallback_provider_id =
            (!fallback_raw.trim().is_empty()).then(|| fallback_raw.trim().to_owned());
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let mut credential_key = if !editing_trimmed.is_empty() {
                    guard
                        .list_provider_profiles()
                        .ok()
                        .and_then(|existing| {
                            existing
                                .into_iter()
                                .find(|p| p.id == editing_trimmed)
                                .map(|p| p.credential_key)
                        })
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                if credential_key.is_empty() && !api_key_owned.is_empty() {
                    credential_key = default_credential_key_for_provider(&trimmed_id);
                }
                let profile = LiliaProviderProfile {
                    id: trimmed_id.clone(),
                    label: trimmed_label.clone(),
                    protocol_family: protocol_owned,
                    endpoint: endpoint_owned,
                    model: model_owned,
                    credential_key,
                    is_default,
                    models,
                    proxy_url,
                    custom_headers,
                    context_window_override: None,
                    model_limits,
                    fallback_provider_id,
                };
                let res = if !editing_trimmed.is_empty() && editing_trimmed != trimmed_id {
                    guard.rename_provider_profile(
                        &editing_trimmed,
                        profile,
                        (!api_key_owned.is_empty()).then_some(api_key_owned.as_str()),
                    )
                } else {
                    guard.save_provider_profile_with_secret(
                        profile,
                        (!api_key_owned.is_empty()).then_some(api_key_owned.as_str()),
                    )
                };
                let payload = collect_providers_sync_payload(&guard).unwrap_or_else(|_| {
                    ProvidersSyncPayload {
                        rows: Vec::new(),
                        env_rows: Vec::new(),
                        provider_ready: false,
                        web_search_cfg: None,
                    }
                });
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: Some(("success", format!("已保存模型服务 `{trimmed_id}`"))),
                        reset_form: true,
                        error: None,
                    },
                    Err(err) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: None,
                        reset_form: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }

        let mut credential_key = if !editing_trimmed.is_empty() {
            self.harness_read()
                .list_provider_profiles()
                .ok()
                .and_then(|existing| {
                    existing
                        .into_iter()
                        .find(|p| p.id == editing_trimmed)
                        .map(|p| p.credential_key)
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        if credential_key.is_empty() && !trimmed_api_key.is_empty() {
            credential_key = default_credential_key_for_provider(&trimmed_id);
        }

        let profile = LiliaProviderProfile {
            id: trimmed_id.clone(),
            label: trimmed_label.clone(),
            protocol_family: protocol_owned,
            endpoint: endpoint_owned,
            model: model_owned,
            credential_key,
            is_default,
            models,
            proxy_url,
            custom_headers,
            context_window_override: None,
            model_limits,
            fallback_provider_id,
        };
        let _saved = if !editing_trimmed.is_empty() && editing_trimmed != trimmed_id {
            self.harness_read().rename_provider_profile(
                &editing_trimmed,
                profile,
                (!trimmed_api_key.is_empty()).then_some(trimmed_api_key),
            )?
        } else {
            self.harness_read().save_provider_profile_with_secret(
                profile,
                (!trimmed_api_key.is_empty()).then_some(trimmed_api_key),
            )?
        };

        self.sync_providers(store)?;
        self.reload_provider_selection(store)?;
        let _ = self.sync_runtime_introspection(store);
        self.sync_telemetry_extras(store);

        self.show_toast(store, "success", format!("已保存模型服务 `{trimmed_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn clear_provider_draft_fields(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        let default_if_first = settings.providers().get_untracked().is_empty();
        settings.draft_api_key().set(String::new());
        settings.editing_provider_id().set(String::new());
        settings.draft_provider_id().set(String::new());
        settings.draft_provider_label().set(String::new());
        settings.provider_advanced_open().set(false);
        settings
            .draft_protocol_family()
            .set(String::from("openai.chat-completions"));
        settings.draft_endpoint().set(String::new());
        settings.draft_provider_model_rows().set(Vec::new());
        settings.draft_provider_model_input().set(String::new());
        settings.draft_provider_proxy_url().set(String::new());
        settings.draft_provider_custom_headers().set(String::new());
        settings.draft_provider_is_default().set(default_if_first);
        settings.provider_test_state().set(ProviderTestStatus::Idle);
        settings.provider_models_loading().set(false);
        settings.provider_models_error().set(String::new());
        settings.provider_draft_open().set(false);
        settings.draft_provider_fallback_id().set(String::new());
        settings
            .draft_provider_baseline()
            .set(ProviderDraftSnapshot::default());
    }

    fn load_provider_draft(store: Store<WorkbenchStore>, profile: LiliaProviderProfile) {
        let settings = store.settings();
        settings.editing_provider_id().set(profile.id.clone());
        settings.draft_provider_id().set(profile.id);
        settings.draft_provider_label().set(profile.label);
        let has_adv = profile.proxy_url.is_some()
            || !profile.custom_headers.is_empty()
            || profile.fallback_provider_id.is_some();
        settings.provider_advanced_open().set(has_adv);
        settings
            .draft_protocol_family()
            .set(profile.protocol_family);
        settings.draft_endpoint().set(profile.endpoint);
        let mut enabled = vec![profile.model.clone()];
        enabled.extend(profile.models.into_iter().filter(|m| m != &profile.model));
        let mut limits = profile.model_limits;
        let rows = enabled
            .into_iter()
            .map(|model| {
                let mut entry = limits.remove(&model).unwrap_or_default();
                if let Some(cw) = profile.context_window_override {
                    entry.context_window.get_or_insert(cw);
                }
                DraftProviderModelRow::new(model, true, entry)
            })
            .collect();
        settings.draft_provider_model_rows().set(rows);
        settings.draft_provider_model_input().set(String::new());
        settings
            .draft_provider_proxy_url()
            .set(profile.proxy_url.unwrap_or_default());
        settings
            .draft_provider_custom_headers()
            .set(format_custom_headers(&profile.custom_headers));
        settings
            .draft_provider_fallback_id()
            .set(profile.fallback_provider_id.unwrap_or_default());
        settings.draft_api_key().set(String::new());
        settings.draft_provider_is_default().set(profile.is_default);
        settings.provider_test_state().set(ProviderTestStatus::Idle);
        settings.provider_models_loading().set(false);
        settings.provider_models_error().set(String::new());
        settings.provider_draft_open().set(true);
        settings
            .draft_provider_baseline()
            .set(provider_draft_snapshot(store));
    }

    pub(in crate::app) fn reload_provider_selection(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let preferred = store.settings().draft_provider_id().get_untracked();
        let mut profiles = self.harness_read().list_provider_profiles()?;
        let chosen = profiles
            .iter()
            .position(|p| p.id == preferred.trim())
            .or_else(|| profiles.iter().position(|p| p.is_default))
            .or((!profiles.is_empty()).then_some(0));
        match chosen {
            Some(index) => Self::load_provider_draft(store, profiles.swap_remove(index)),
            None => Self::clear_provider_draft_fields(store),
        }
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
        let profiles = self.harness_read().list_provider_profiles()?;
        let Some(profile) = profiles.into_iter().find(|p| p.id == provider_id) else {
            return Ok(());
        };
        Self::load_provider_draft(store, profile);
        store.settings().provider_catalog_open().set(false);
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
        let editing = store.settings().editing_provider_id().get_untracked();
        if editing.trim().is_empty() {
            Self::clear_provider_draft_fields(store);
        } else {
            store.settings().draft_provider_id().set(editing);
        }
        self.reload_provider_selection(store)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_provider_catalog(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        open: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        session.store.settings().provider_catalog_open().set(open);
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
        let reset_form = store.settings().editing_provider_id().get_untracked() == provider_id;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let id_owned = provider_id.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard.delete_provider_profile(&id_owned);
                let payload = collect_providers_sync_payload(&guard).unwrap_or_else(|_| {
                    ProvidersSyncPayload {
                        rows: Vec::new(),
                        env_rows: Vec::new(),
                        provider_ready: false,
                        web_search_cfg: None,
                    }
                });
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: Some(("info", format!("已删除模型服务 `{id_owned}`"))),
                        reset_form,
                        error: None,
                    },
                    Err(err) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: None,
                        reset_form: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let _ = self.harness_read().delete_provider_profile(provider_id)?;
        self.sync_providers(store)?;
        if reset_form {
            self.reload_provider_selection(store)?;
        }
        let _ = self.sync_runtime_introspection(store);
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let id_owned = provider_id.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard.set_default_provider_profile(&id_owned);
                let payload = collect_providers_sync_payload(&guard).unwrap_or_else(|_| {
                    ProvidersSyncPayload {
                        rows: Vec::new(),
                        env_rows: Vec::new(),
                        provider_ready: false,
                        web_search_cfg: None,
                    }
                });
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: Some(("success", format!("已切换默认模型服务 `{id_owned}`"))),
                        reset_form: false,
                        error: None,
                    },
                    Err(err) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: None,
                        reset_form: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let _ = self
            .harness_read()
            .set_default_provider_profile(provider_id)?;
        self.sync_providers(store)?;
        let _ = self.sync_runtime_introspection(store);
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let env_owned = env_var.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard.import_env_provider(&env_owned);
                let payload = collect_providers_sync_payload(&guard).unwrap_or_else(|_| {
                    ProvidersSyncPayload {
                        rows: Vec::new(),
                        env_rows: Vec::new(),
                        provider_ready: false,
                        web_search_cfg: None,
                    }
                });
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: Some(("success", format!("已从 {env_owned} 导入凭据到钥匙串"))),
                        reset_form: false,
                        error: None,
                    },
                    Err(err) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: None,
                        reset_form: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let _ = self.harness_read().import_env_provider(env_var)?;
        self.sync_providers(store)?;
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(store, "success", format!("已从 {env_var} 导入凭据到钥匙串"));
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
        let settings = store.settings();
        let catalog_entry = lilia_harness::builtin_provider_presets()
            .into_iter()
            .find(|entry| entry.id == preset);
        let is_custom = catalog_entry.is_none();
        let entry = catalog_entry.unwrap_or_else(|| lilia_harness::LiliaProviderPreset {
            id: String::from("custom"),
            profile_id: String::from("custom-provider"),
            label: String::from("自定义模型服务"),
            protocol_family: String::from("openai.chat-completions"),
            endpoint: String::new(),
            default_model: String::new(),
            models: Vec::new(),
            env_var: None,
            base_url_env_var: None,
        });
        let default_if_first = settings.providers().get_untracked().is_empty();
        settings.editing_provider_id().set(String::new());
        settings.draft_provider_id().set(entry.profile_id);
        settings.draft_provider_label().set(entry.label);
        settings.provider_advanced_open().set(is_custom);
        settings.draft_protocol_family().set(entry.protocol_family);
        settings.draft_endpoint().set(entry.endpoint);
        let mut preset_models = Vec::new();
        if !entry.default_model.is_empty() {
            preset_models.push(entry.default_model.clone());
        }
        preset_models.extend(
            entry
                .models
                .into_iter()
                .filter(|m| m != &entry.default_model),
        );
        settings.draft_provider_model_rows().set(
            preset_models
                .into_iter()
                .map(|model| DraftProviderModelRow::new(model, true, LiliaModelLimits::default()))
                .collect(),
        );
        settings.draft_provider_model_input().set(String::new());
        settings.draft_provider_proxy_url().set(String::new());
        settings.draft_provider_custom_headers().set(String::new());
        settings.draft_provider_fallback_id().set(String::new());
        settings.draft_api_key().set(String::new());
        settings.draft_provider_is_default().set(default_if_first);
        settings.provider_test_state().set(ProviderTestStatus::Idle);
        settings.provider_models_loading().set(false);
        settings.provider_models_error().set(String::new());
        settings
            .draft_provider_baseline()
            .set(ProviderDraftSnapshot::default());
        settings.provider_draft_open().set(true);
        settings.provider_catalog_open().set(false);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn sync_providers(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let settings = store.settings();
        let guard = self.harness_read();
        let providers = guard.list_provider_profiles()?;
        let rows = provider_rows_from_profiles(&providers);
        if settings.providers().get_untracked() != rows {
            settings.providers().set(rows);
        }
        let env_rows = detected_env_rows_from_harness(&guard.detect_env_providers());
        if settings.detected_env_providers().get_untracked() != env_rows {
            settings.detected_env_providers().set(env_rows);
        }
        let provider_ready = guard.has_registered_provider();
        if settings.provider_ready().get_untracked() != provider_ready {
            settings.provider_ready().set(provider_ready);
        }
        Ok(())
    }

    fn build_draft_provider_profile(
        &self,
        store: Store<WorkbenchStore>,
    ) -> (LiliaProviderProfile, Option<String>, String) {
        let settings = store.settings();
        let id = settings
            .draft_provider_id()
            .get_untracked()
            .trim()
            .to_owned();
        let protocol_family = settings
            .draft_protocol_family()
            .get_untracked()
            .trim()
            .to_owned();
        let endpoint = settings.draft_endpoint().get_untracked().trim().to_owned();
        let model = resolve_enabled_models(&settings.draft_provider_model_rows().get_untracked())
            .map(|(primary, _)| primary)
            .unwrap_or_default();
        let editing_id = settings.editing_provider_id().get_untracked();
        let editing_trimmed = editing_id.trim();
        let credential_key = if !editing_trimmed.is_empty() && id == editing_trimmed {
            self.harness_read()
                .list_provider_profiles()
                .ok()
                .and_then(|existing| {
                    existing
                        .into_iter()
                        .find(|p| p.id == editing_trimmed)
                        .map(|p| p.credential_key)
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        let api_key = settings.draft_api_key().get_untracked();
        let secret_override = (!api_key.trim().is_empty()).then(|| api_key.trim().to_owned());
        let label = if id.is_empty() {
            String::from("当前配置")
        } else {
            id.clone()
        };
        let proxy_raw = settings.draft_provider_proxy_url().get_untracked();
        let proxy_url = (!proxy_raw.trim().is_empty()).then(|| proxy_raw.trim().to_owned());
        let custom_headers =
            parse_custom_headers(&settings.draft_provider_custom_headers().get_untracked());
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
            proxy_url,
            custom_headers,
            ..Default::default()
        };
        (profile, secret_override, label)
    }

    pub(in crate::app) fn start_test_provider_connection(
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
        let settings = store.settings();
        let (profile, secret_override, label) = if let Some(id) = target_id {
            let profiles = self.harness_read().list_provider_profiles()?;
            let Some(found) = profiles.into_iter().find(|p| p.id == id) else {
                return Err(DesktopError::Harness(HarnessError::Agent(format!(
                    "未找到模型服务 `{id}`"
                ))));
            };
            let label = found.label.clone();
            (found, None, label)
        } else {
            self.build_draft_provider_profile(store)
        };

        settings
            .provider_test_state()
            .set(ProviderTestStatus::Testing(format!(
                "正在测试 `{label}` 连接..."
            )));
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
            dispatch_ctx.dispatch(SettingsMsg::ProviderConnectionTested { label, result }.into());
        });
        Ok(())
    }

    pub(in crate::app) fn start_fetch_provider_models(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let endpoint = settings.draft_endpoint().get_untracked();
        let trimmed_endpoint = endpoint.trim();
        if !(trimmed_endpoint.starts_with("http://") || trimmed_endpoint.starts_with("https://")) {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先填写以 http:// 或 https:// 开头的接口地址",
            ))));
        }
        let (profile, secret_override, _label) = self.build_draft_provider_profile(store);
        settings.provider_models_loading().set(true);
        settings.provider_models_error().set(String::new());
        cx.flush_reactive()?;

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let result =
                    list_provider_models_with_metadata(&profile, secret_override.as_deref())
                        .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(SettingsMsg::ProviderModelsLoaded { result }.into());
            });
            return Ok(());
        }
        let result = list_provider_models_with_metadata(&profile, secret_override.as_deref())
            .map_err(|err| err.to_string());
        self.handle_provider_models_loaded(window_id, cx, result)
    }

    pub fn handle_provider_models_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        result: Result<Vec<DiscoveredProviderModel>, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        settings.provider_models_loading().set(false);
        match result {
            Ok(models) if models.is_empty() => {
                settings
                    .provider_models_error()
                    .set(String::from("服务端未返回可用模型列表，请手动添加模型"));
                self.show_toast(store, "warning", "未发现可用模型，请手动添加模型");
            }
            Ok(models) => {
                let count = models.len();
                settings.draft_provider_model_rows().update(|rows| {
                    let enable_fetched = !rows.iter().any(|row| row.enabled);
                    for discovered in &models {
                        if let Some(existing) = rows.iter_mut().find(|row| row.id == discovered.id)
                        {
                            if existing.context_window.trim().is_empty()
                                && let Some(cw) = discovered.limits.context_window
                            {
                                existing.context_window = cw.to_string();
                            }
                            if existing.max_output.trim().is_empty()
                                && let Some(max_out) = discovered.limits.max_output_tokens
                            {
                                existing.max_output = max_out.to_string();
                            }
                        } else {
                            rows.push(DraftProviderModelRow::new(
                                discovered.id.clone(),
                                false,
                                discovered.limits,
                            ));
                        }
                    }
                    if enable_fetched {
                        for row in rows.iter_mut() {
                            row.enabled = models.iter().any(|m| m.id == row.id);
                        }
                    }
                });
                settings.provider_models_error().set(String::new());
                self.show_toast(store, "success", format!("已获取 {count} 个可用模型"));
            }
            Err(err) => {
                settings.provider_models_error().set(err.clone());
                self.show_toast(store, "warning", format!("获取模型列表失败：{err}"));
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn handle_provider_connection_tested(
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
        let summary = format!("{label}: {}", result.message);
        store.settings().provider_test_state().set(if result.ok {
            ProviderTestStatus::Ok(summary.clone())
        } else {
            ProviderTestStatus::Err(summary.clone())
        });
        self.show_toast(
            store,
            if result.ok { "success" } else { "warning" },
            summary,
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn load_web_search_settings_state(&self) -> WebSearchSettingsState {
        let guard = self.harness_read();
        let cfg = guard.load_web_search_config().unwrap_or_default();
        let has_api_key = guard.has_web_search_api_key(&cfg);
        WebSearchSettingsState {
            provider: cfg.provider.as_str().to_owned(),
            endpoint_override: cfg.endpoint_override.unwrap_or_default(),
            max_results: cfg.max_results,
            has_api_key,
        }
    }

    pub(in crate::app) fn sync_web_search(&self, store: Store<WorkbenchStore>) {
        let cfg = self.load_web_search_settings_state();
        let settings = store.settings();
        if settings.web_search_provider().get_untracked() != cfg.provider {
            settings.web_search_provider().set(cfg.provider);
        }
        if settings.web_search_endpoint().get_untracked() != cfg.endpoint_override {
            settings.web_search_endpoint().set(cfg.endpoint_override);
        }
        let max_str = cfg.max_results.to_string();
        if settings.web_search_max_results().get_untracked() != max_str {
            settings.web_search_max_results().set(max_str);
        }
        if settings.web_search_has_key().get_untracked() != cfg.has_api_key {
            settings.web_search_has_key().set(cfg.has_api_key);
        }
    }

    pub fn select_web_search_provider(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let settings = session.store.settings();
        let provider_kind = WebSearchProviderKind::from_str_id(provider).ok_or_else(|| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "不支持的搜索提供方: {provider}"
            )))
        })?;
        let guard = self.harness_read();
        let mut cfg = guard.load_web_search_config().unwrap_or_default();
        if cfg.provider != provider_kind {
            cfg.provider = provider_kind;
            cfg.credential_key = None;
        }
        let has_key = guard.has_web_search_api_key(&cfg);
        drop(guard);
        settings
            .web_search_provider()
            .set(provider_kind.as_str().to_owned());
        settings.web_search_has_key().set(has_key);
        settings.web_search_api_key().set(String::new());
        cx.flush_reactive()?;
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
        let settings = store.settings();
        let provider_raw = settings.web_search_provider().get_untracked();
        let endpoint = settings.web_search_endpoint().get_untracked();
        let max_results_raw = settings.web_search_max_results().get_untracked();
        let api_key = settings.web_search_api_key().get_untracked();

        let provider_kind = WebSearchProviderKind::from_str_id(&provider_raw).ok_or_else(|| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "不支持的搜索提供方: {provider_raw}"
            )))
        })?;
        let trimmed_endpoint = endpoint.trim();
        if !trimmed_endpoint.is_empty()
            && !(trimmed_endpoint.starts_with("http://")
                || trimmed_endpoint.starts_with("https://"))
        {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "自定义搜索地址必须以 http:// 或 https:// 开头",
            ))));
        }
        let max_results = max_results_raw
            .trim()
            .parse::<usize>()
            .map_err(|_| {
                DesktopError::Harness(HarnessError::Agent(String::from(
                    "最大结果数必须为 1 到 20 之间的整数",
                )))
            })?
            .clamp(1, 20);
        let endpoint_override = (!trimmed_endpoint.is_empty()).then(|| trimmed_endpoint.to_owned());
        let cfg = WebSearchConfig {
            provider: provider_kind,
            credential_key: None,
            endpoint_override,
            max_results,
            timeout_ms: WebSearchConfig::default().timeout_ms,
        };

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let api_key_owned = (!api_key.trim().is_empty()).then_some(api_key);
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard.save_web_search_config(cfg, api_key_owned.as_deref());
                let payload = collect_providers_sync_payload(&guard).unwrap_or_else(|_| {
                    ProvidersSyncPayload {
                        rows: Vec::new(),
                        env_rows: Vec::new(),
                        provider_ready: false,
                        web_search_cfg: None,
                    }
                });
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: Some(("success", String::from("已保存联网搜索配置并更新引擎"))),
                        reset_form: false,
                        error: None,
                    },
                    Err(err) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: None,
                        reset_form: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }

        let guard = self.harness_read();
        let saved = guard.save_web_search_config(
            cfg,
            (!api_key.trim().is_empty()).then_some(api_key.as_str()),
        )?;
        let has_key = guard.has_web_search_api_key(&saved);
        drop(guard);

        settings.web_search_api_key().set(String::new());
        settings
            .web_search_provider()
            .set(saved.provider.as_str().to_owned());
        settings
            .web_search_endpoint()
            .set(saved.endpoint_override.unwrap_or_default());
        settings
            .web_search_max_results()
            .set(saved.max_results.to_string());
        settings.web_search_has_key().set(has_key);
        self.show_toast(store, "success", "已保存联网搜索配置并更新引擎");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn clear_web_search_api_key(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let provider_raw = settings.web_search_provider().get_untracked();
        let provider_kind = WebSearchProviderKind::from_str_id(&provider_raw).ok_or_else(|| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "不支持的搜索提供方: {provider_raw}"
            )))
        })?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let saved_cfg = guard.load_web_search_config().unwrap_or_default();
                let cred_key = resolve_search_credential_key(&saved_cfg, provider_kind);
                let res = cred_key
                    .as_deref()
                    .map(delete_search_api_key)
                    .transpose()
                    .map_err(|err| err.to_string());
                let payload = collect_providers_sync_payload(&guard).unwrap_or_else(|_| {
                    ProvidersSyncPayload {
                        rows: Vec::new(),
                        env_rows: Vec::new(),
                        provider_ready: false,
                        web_search_cfg: None,
                    }
                });
                drop(guard);
                let msg = match res {
                    Ok(_) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: Some(("info", String::from("已清除联网搜索凭据"))),
                        reset_form: false,
                        error: None,
                    },
                    Err(err) => SettingsMsg::ProvidersSynced {
                        payload: Box::new(payload),
                        toast: None,
                        reset_form: false,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let saved_cfg = self
            .harness_read()
            .load_web_search_config()
            .unwrap_or_default();
        let cred_key = resolve_search_credential_key(&saved_cfg, provider_kind);
        if let Some(key) = cred_key {
            delete_search_api_key(&key)
                .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        }
        settings.web_search_api_key().set(String::new());
        settings.web_search_has_key().set(false);
        self.show_toast(store, "info", "已清除联网搜索凭据");
        cx.flush_reactive()?;
        Ok(())
    }

    /// The agents are the same in all windows, and automations may have steps for them.
    fn custom_profiles_changed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        for session in self.windows.values() {
            self.show_custom_profiles(session.store);
        }
        self.sync_permission_rules(store);
        self.automations_changed(window_id, cx, None)
    }

    pub(crate) fn sync_custom_profiles(&self, store: Store<WorkbenchStore>) {
        self.show_custom_profiles(store);
        self.sync_permission_rules(store);
    }

    fn show_custom_profiles(&self, store: Store<WorkbenchStore>) {
        let conv = store.conversation();
        let settings = store.settings();
        let guard = self.harness_read();
        let active_profile_id = guard.active_profile_spec().profile_id.clone();
        let active_name = active_profile_id
            .strip_prefix("lilia.profile.custom.")
            .unwrap_or_default()
            .to_owned();
        if conv.composer().active_profile_name().get_untracked() != active_name {
            conv.composer().active_profile_name().set(active_name);
        }
        let custom_list = guard.list_custom_profiles().unwrap_or_default();
        let rows = custom_profile_rows(&custom_list, &active_profile_id);
        let extras: BTreeMap<String, CustomProfileExtra> = custom_list
            .iter()
            .map(|p| (p.name.clone(), custom_profile_extra_from_spec(&p.spec)))
            .collect();
        if conv.composer().custom_profiles().get_untracked() != rows {
            conv.composer().custom_profiles().set(rows);
        }
        if settings.custom_profile_extras().get_untracked() != extras {
            settings.custom_profile_extras().set(extras);
        }
    }

    fn sync_command_isolation(&self, store: Store<WorkbenchStore>) {
        let prefs = self.harness_read().command_isolation();
        let settings = store.settings();
        settings.isolation_enabled().set(prefs.enabled);
        settings
            .isolation_network_allowed()
            .set(prefs.network_allowed);
        let paths: Vec<_> = prefs
            .writable_paths
            .iter()
            .map(|path| path.to_string_lossy())
            .collect();
        show_saved(
            settings.draft_isolation_writable_paths(),
            settings.saved_isolation_writable_paths(),
            paths.join("\n"),
        );
        settings
            .isolation_support()
            .set(Some(lilia_harness::isolation_support()));
    }

    pub(in crate::app) fn update_command_isolation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        change: impl FnOnce(&mut lilia_harness::CommandIsolationPrefs),
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mut prefs = self.harness_read().command_isolation();
        change(&mut prefs);
        let saved = self.harness_read().set_command_isolation(prefs);
        if saved.is_ok() {
            self.sync_command_isolation(store);
        }
        cx.flush_reactive()?;
        Ok(saved?)
    }

    fn sync_flow_cost_limit(&self, store: Store<WorkbenchStore>) {
        let limit = self.harness_read().flow_cost_limit_cents();
        let limit = limit.map(cents_text).unwrap_or_default();
        let settings = store.settings();
        show_saved(
            settings.draft_flow_cost_limit(),
            settings.saved_flow_cost_limit(),
            limit,
        );
    }

    pub(in crate::app) fn save_flow_cost_limit(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let typed = store.settings().draft_flow_cost_limit().get_untracked();
        let Ok(limit) = parse_cost_limit_cents(&typed) else {
            return Ok(());
        };
        self.harness_read().set_flow_cost_limit_cents(limit)?;
        for session in self.windows.values() {
            self.sync_flow_cost_limit(session.store);
        }
        let settings = store.settings();
        let saved = settings.saved_flow_cost_limit().get_untracked();
        settings.draft_flow_cost_limit().set(saved);
        self.show_toast(store, "success", "已保存费用上限");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn sync_permission_rules(&self, store: Store<WorkbenchStore>) {
        self.sync_command_isolation(store);
        self.sync_flow_cost_limit(store);
        let rows: Vec<PermissionRuleRow> = self
            .harness_read()
            .list_permission_rules()
            .into_iter()
            .map(|rule| {
                let command_prefix = rule.command_prefix.unwrap_or_default();
                let path_glob = rule.path_glob.unwrap_or_default();
                let mut parts = Vec::new();
                if !command_prefix.is_empty() {
                    parts.push(format!("命令前缀：{command_prefix}"));
                }
                if !path_glob.is_empty() {
                    parts.push(format!("路径通配：{path_glob}"));
                }
                let scope_summary = parts.join(" · ");
                let action = match rule.action {
                    PermissionRuleAction::Allow => String::from("allow"),
                    PermissionRuleAction::Deny => String::from("deny"),
                    PermissionRuleAction::Ask => String::from("ask"),
                };
                PermissionRuleRow {
                    id: rule.id,
                    action,
                    tool_pattern: rule.tool,
                    command_prefix,
                    path_glob,
                    enabled: rule.enabled,
                    scope_summary,
                }
            })
            .collect();
        if store.settings().permission_rules().get_untracked() != rows {
            store.settings().permission_rules().set(rows);
        }
    }

    pub(in crate::app) fn add_draft_provider_model(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        model: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let settings = session.store.settings();
        let trimmed = model.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        settings.draft_provider_model_rows().update(|rows| {
            match rows.iter_mut().find(|row| row.id == trimmed) {
                Some(row) => row.enabled = true,
                None => rows.push(DraftProviderModelRow::new(
                    trimmed,
                    true,
                    LiliaModelLimits::default(),
                )),
            }
        });
        settings.draft_provider_model_input().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn toggle_draft_provider_model(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        model: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        session
            .store
            .settings()
            .draft_provider_model_rows()
            .update(|rows| {
                if let Some(row) = rows.iter_mut().find(|row| row.id == model) {
                    row.enabled = !row.enabled;
                }
            });
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn set_draft_default_model(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        model: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        session
            .store
            .settings()
            .draft_provider_model_rows()
            .update(|rows| {
                if let Some(index) = rows.iter().position(|row| row.id == model) {
                    let mut row = rows.remove(index);
                    row.enabled = true;
                    rows.insert(0, row);
                }
            });
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn reset_permission_rule_form(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings
            .draft_editing_permission_rule_id()
            .set(String::new());
        settings.draft_permission_tool().set(String::new());
        settings
            .draft_permission_command_prefix()
            .set(String::new());
        settings.draft_permission_path_glob().set(String::new());
        settings
            .draft_permission_action()
            .set(String::from("allow"));
        settings.draft_permission_enabled().set(true);
        settings.active_editor().set(SettingsEditor::None);
    }

    pub(crate) fn add_permission_rule_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let tool = settings
            .draft_permission_tool()
            .get_untracked()
            .trim()
            .to_owned();
        if tool.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入工具名称",
            ))));
        }
        let command_prefix = {
            let raw = settings.draft_permission_command_prefix().get_untracked();
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let path_glob = {
            let raw = settings.draft_permission_path_glob().get_untracked();
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let action = match settings
            .draft_permission_action()
            .get_untracked()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "allow" => PermissionRuleAction::Allow,
            "deny" => PermissionRuleAction::Deny,
            _ => PermissionRuleAction::Ask,
        };
        let editing_id = settings.draft_editing_permission_rule_id().get_untracked();
        let editing_trimmed = editing_id.trim();
        let is_editing = !editing_trimmed.is_empty();
        let rule_id = if is_editing {
            editing_trimmed.to_owned()
        } else {
            format!("rule-{}", uuid_suffix())
        };
        let enabled = if is_editing {
            settings.draft_permission_enabled().get_untracked()
        } else {
            true
        };
        self.harness_read().upsert_permission_rule(PermissionRule {
            id: rule_id,
            tool: tool.clone(),
            command_prefix,
            path_glob,
            action,
            enabled,
        })?;
        Self::reset_permission_rule_form(store);
        self.sync_permission_rules(store);
        self.show_toast(
            store,
            "success",
            if is_editing {
                format!("已更新权限规则：{tool}")
            } else {
                format!("已添加权限规则：{tool}")
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(crate) fn edit_permission_rule_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rule_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        if let Some(rule) = self
            .harness_read()
            .list_permission_rules()
            .into_iter()
            .find(|r| r.id == rule_id)
        {
            settings.draft_editing_permission_rule_id().set(rule.id);
            settings.draft_permission_tool().set(rule.tool);
            settings
                .draft_permission_command_prefix()
                .set(rule.command_prefix.unwrap_or_default());
            settings
                .draft_permission_path_glob()
                .set(rule.path_glob.unwrap_or_default());
            settings.draft_permission_action().set(match rule.action {
                PermissionRuleAction::Allow => String::from("allow"),
                PermissionRuleAction::Deny => String::from("deny"),
                PermissionRuleAction::Ask => String::from("ask"),
            });
            settings.draft_permission_enabled().set(rule.enabled);
            settings.active_editor().set(SettingsEditor::PermissionRule);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn cancel_edit_permission_rule_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        Self::reset_permission_rule_form(session.store);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(crate) fn toggle_permission_rule_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rule_id: &str,
        enabled: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let found = self
            .harness_read()
            .list_permission_rules()
            .into_iter()
            .find(|r| r.id == rule_id);
        if let Some(mut rule) = found {
            rule.enabled = enabled;
            let tool = rule.tool.clone();
            self.harness_read().upsert_permission_rule(rule)?;
            if store
                .settings()
                .draft_editing_permission_rule_id()
                .get_untracked()
                == rule_id
            {
                store.settings().draft_permission_enabled().set(enabled);
            }
            self.sync_permission_rules(store);
            self.show_toast(
                store,
                "info",
                if enabled {
                    format!("已启用权限规则：{tool}")
                } else {
                    format!("已停用权限规则：{tool}")
                },
            );
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn remove_permission_rule_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rule_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store
            .settings()
            .draft_editing_permission_rule_id()
            .get_untracked()
            == rule_id
        {
            Self::reset_permission_rule_form(store);
        }
        let removed = self.harness_read().remove_permission_rule(rule_id)?;
        self.sync_permission_rules(store);
        if removed {
            self.show_toast(store, "info", "已删除权限规则");
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn reset_custom_profile_form(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings.draft_editing_profile_name().set(String::new());
        settings.draft_profile_name().set(String::new());
        settings.draft_profile_display_name().set(String::new());
        settings
            .draft_profile_base_mode()
            .set(String::from("standard"));
        settings.draft_profile_model_id().set(String::new());
        settings.draft_profile_instructions().set(String::new());
        settings.draft_profile_tool_allowlist().set(String::new());
        settings.draft_profile_context_providers().set(
            LiliaProfileSpec::default_for_mode(LiliaMode::Standard)
                .enabled_context_providers
                .join(", "),
        );
        settings.draft_profile_max_steps().set(String::new());
        settings
            .draft_profile_default_permission_mode()
            .set(String::new());
        settings.active_editor().set(SettingsEditor::None);
    }

    pub fn set_draft_profile_base_mode_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        mode: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let settings = session.store.settings();
        let prev_mode = parse_lilia_mode(&settings.draft_profile_base_mode().get_untracked());
        let prev_default = LiliaProfileSpec::default_for_mode(prev_mode)
            .enabled_context_providers
            .join(", ");
        let cur_providers = settings.draft_profile_context_providers().get_untracked();
        settings.draft_profile_base_mode().set(mode.to_owned());
        if settings
            .draft_editing_profile_name()
            .get_untracked()
            .trim()
            .is_empty()
            && (cur_providers.trim().is_empty() || cur_providers.trim() == prev_default)
        {
            let next_mode = parse_lilia_mode(mode);
            settings.draft_profile_context_providers().set(
                LiliaProfileSpec::default_for_mode(next_mode)
                    .enabled_context_providers
                    .join(", "),
            );
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_draft_profile_context_provider_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let settings = session.store.settings();
        let target = provider_id.trim();
        if target.is_empty() {
            return Ok(());
        }
        let mut list =
            parse_csv_or_lines(&settings.draft_profile_context_providers().get_untracked());
        if let Some(pos) = list.iter().position(|item| item == target) {
            list.remove(pos);
        } else {
            list.push(target.to_owned());
        }
        settings
            .draft_profile_context_providers()
            .set(list.join(", "));
        cx.flush_reactive()?;
        Ok(())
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
        let conv = store.conversation();
        let settings = store.settings();
        let name = settings.draft_profile_name().get_untracked();
        let trimmed_name = name.trim().to_owned();
        if trimmed_name.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Profile(String::from(
                "请输入自定义配置名称",
            ))));
        }
        let editing_name = settings.draft_editing_profile_name().get_untracked();
        let editing_trimmed = editing_name.trim().to_owned();
        let was_active = if !editing_trimmed.is_empty() {
            conv.composer().active_profile_name().get_untracked() == editing_trimmed
        } else {
            conv.composer().active_profile_name().get_untracked() == trimmed_name
        };

        let base_mode = parse_lilia_mode(&settings.draft_profile_base_mode().get_untracked());
        let model_override = settings.draft_profile_model_id().get_untracked();
        let instructions_raw = settings.draft_profile_instructions().get_untracked();
        let tool_allowlist_raw = settings.draft_profile_tool_allowlist().get_untracked();
        let context_providers_raw = settings.draft_profile_context_providers().get_untracked();
        let max_steps_raw = settings.draft_profile_max_steps().get_untracked();
        let default_perm_raw = settings
            .draft_profile_default_permission_mode()
            .get_untracked();

        let max_steps = parse_optional_positive_u32(&max_steps_raw)?;
        let default_permission_mode = parse_optional_profile_permission_mode(&default_perm_raw);
        let parsed_allowlist = parse_csv_or_lines(&tool_allowlist_raw);
        let parsed_providers = parse_csv_or_lines(&context_providers_raw);

        let defaults = LiliaProfileSpec::default_for_mode(base_mode);
        let mut spec = if editing_trimmed.is_empty() {
            defaults.clone()
        } else {
            let stored = self.harness_read().load_custom_profile(&editing_trimmed);
            stored.map_err(|_| {
                let gone = "这个自定义配置已被删除或无法读取，不能继续修改";
                HarnessError::Profile(gone.into())
            })?
        };
        spec.mode = base_mode;
        if editing_trimmed != trimmed_name {
            spec.profile_id = defaults.profile_id;
        }
        let model = model_override.trim();
        if model.is_empty() {
            spec.model_id = defaults.model_id;
            spec.provider_instance_id = defaults.provider_instance_id;
            spec.protocol_family = defaults.protocol_family;
            spec.adapter_id = defaults.adapter_id;
        } else {
            spec.model_id = model.to_owned();
        }
        let custom_lines: Vec<String> = instructions_raw
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let known = lilia_harness::filter_user_custom_instructions(&spec.system_instructions);
        let known = known.join("\n");
        let known = known.lines().map(str::trim).filter(|line| !line.is_empty());
        if !known.eq(custom_lines.iter().map(String::as_str)) {
            spec.system_instructions = custom_lines;
        }
        // An empty list allows no tools, no list allows all.
        if parsed_allowlist != *spec.tool_allowlist.as_deref().unwrap_or_default() {
            spec.tool_allowlist = (!parsed_allowlist.is_empty()).then_some(parsed_allowlist);
        }
        spec.enabled_context_providers = parsed_providers;
        spec.max_steps = max_steps;
        spec.display_name = Some(settings.draft_profile_display_name().get_untracked());
        spec.default_permission_mode = default_permission_mode;

        self.harness_read()
            .save_custom_profile(&trimmed_name, &spec)?;
        if !editing_trimmed.is_empty() && editing_trimmed != trimmed_name {
            let _ = self.harness_write().delete_custom_profile(&editing_trimmed);
        }
        if was_active {
            let activated = self
                .harness_write()
                .activate_custom_profile(&trimmed_name)?;
            conv.composer()
                .active_mode()
                .set(activated.mode.as_str().to_owned());
            let _ = self.sync_runtime_introspection(store);
        }

        Self::reset_custom_profile_form(store);
        self.custom_profiles_changed(window_id, cx, store)?;
        self.show_toast(
            store,
            "success",
            format!("已保存自定义配置 `{}`", agent_label(store, &trimmed_name)),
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
        let settings = session.store.settings();
        let spec = self.harness_read().load_custom_profile(name)?;
        settings.draft_editing_profile_name().set(name.to_owned());
        settings.draft_profile_name().set(name.to_owned());
        settings
            .draft_profile_display_name()
            .set(spec.display_name.unwrap_or_default());
        settings
            .draft_profile_base_mode()
            .set(spec.mode.as_str().to_owned());
        settings.draft_profile_model_id().set(spec.model_id);
        let filtered_instructions =
            lilia_harness::filter_user_custom_instructions(&spec.system_instructions);
        settings
            .draft_profile_instructions()
            .set(filtered_instructions.join("\n"));
        settings
            .draft_profile_tool_allowlist()
            .set(spec.tool_allowlist.unwrap_or_default().join(", "));
        settings
            .draft_profile_context_providers()
            .set(spec.enabled_context_providers.join(", "));
        settings
            .draft_profile_max_steps()
            .set(spec.max_steps.map(|v| v.to_string()).unwrap_or_default());
        settings.draft_profile_default_permission_mode().set(
            spec.default_permission_mode
                .map(|m| m.as_str().to_owned())
                .unwrap_or_default(),
        );
        settings.active_editor().set(SettingsEditor::Profile);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_edit_custom_profile_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        Self::reset_custom_profile_form(session.store);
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
        let spec = self.harness_write().activate_custom_profile(name)?;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if let Ok(conversation) = ConversationId::new(&conversation_id) {
            self.harness_read()
                .set_conversation_mode_override(&conversation, None)?;
            self.sync_session_state(store, &conversation_id);
        }
        store
            .conversation()
            .composer()
            .active_mode()
            .set(spec.mode.as_str().to_owned());
        self.sync_custom_profiles(store);
        let _ = self.sync_runtime_introspection(store);
        let label = agent_label(store, name);
        self.show_toast(store, "success", format!("已启用自定义配置 `{label}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn deactivate_custom_profile_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let target_mode = self.harness_read().active_profile_spec().mode;
        self.harness_write().switch_mode(target_mode)?;
        store
            .conversation()
            .composer()
            .active_mode()
            .set(target_mode.as_str().to_owned());
        self.sync_custom_profiles(store);
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(store, "info", "已停用自定义配置，恢复内建模式");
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
        let conv = store.conversation();
        let settings = store.settings();
        let was_active = conv.composer().active_profile_name().get_untracked() == name;
        let label = agent_label(store, name);
        self.harness_write().delete_custom_profile(name)?;
        if was_active {
            self.harness_write().switch_mode(LiliaMode::Standard)?;
            conv.composer().active_mode().set(String::from("standard"));
        }
        if settings.draft_editing_profile_name().get_untracked() == name
            || settings.draft_profile_name().get_untracked() == name
        {
            Self::reset_custom_profile_form(store);
        }
        self.custom_profiles_changed(window_id, cx, store)?;
        let _ = self.sync_runtime_introspection(store);
        self.show_toast(store, "info", format!("已删除自定义配置 `{label}`"));
        cx.flush_reactive()?;
        Ok(())
    }
}

pub(in crate::app) fn custom_profile_extra_from_spec(
    spec: &LiliaProfileSpec,
) -> CustomProfileExtra {
    let tool_allowlist_summary = spec
        .tool_allowlist
        .as_ref()
        .filter(|list| !list.is_empty())
        .map(|list| list.join(", "))
        .unwrap_or_default();
    let context_providers_summary = if spec.enabled_context_providers.is_empty() {
        String::from("未挂载")
    } else {
        format!("{} 项上下文", spec.enabled_context_providers.len())
    };
    let max_steps_label = spec
        .max_steps
        .map(|s| format!("最多 {s} 步"))
        .unwrap_or_default();
    let default_permission_mode_label = spec
        .default_permission_mode
        .map(|m| permission_mode_label_zh(m.as_str()).to_owned())
        .unwrap_or_default();
    CustomProfileExtra {
        tool_allowlist_summary,
        context_providers_summary,
        max_steps_label,
        default_permission_mode_label,
    }
}

fn parse_lilia_mode(raw: &str) -> LiliaMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" => LiliaMode::Minimal,
        "code" => LiliaMode::Code,
        "creator" => LiliaMode::Creator,
        _ => LiliaMode::Standard,
    }
}

fn parse_csv_or_lines(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', '，', '\n', '\r']) {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn parse_optional_positive_u32(raw: &str) -> Result<Option<u32>, DesktopError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = trimmed
        .parse::<u32>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| {
            DesktopError::Harness(HarnessError::Profile(String::from(
                "最大步数限制必须为大于 0 的整数",
            )))
        })?;
    Ok(Some(parsed))
}

fn parse_optional_profile_permission_mode(raw: &str) -> Option<LiliaPermissionMode> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return None;
    }
    LiliaPermissionMode::from_str_lossy(trimmed)
}

pub(in crate::app) fn custom_profile_rows(
    profiles: &[NamedCustomProfile],
    active_profile_id: &str,
) -> Vec<CustomProfileRow> {
    let named = profiles
        .iter()
        .map(|one| (one.name.as_str(), one.spec.display_name.as_deref()));
    let taken = LiliaMode::ALL.map(|mode| mode_label_zh(mode.as_str()));
    let taken = [&taken[..], &["代码模式", DEFAULT_AGENT_LABEL]].concat();
    let mut labels = agent_labels(named, &taken);
    let rows = profiles.iter().map(|profile| {
        let label = labels.remove(&profile.name);
        custom_profile_row(profile, label, active_profile_id)
    });
    rows.collect()
}

fn custom_profile_row(
    profile: &NamedCustomProfile,
    label: Option<String>,
    active_profile_id: &str,
) -> CustomProfileRow {
    let instruction_preview =
        lilia_harness::filter_user_custom_instructions(&profile.spec.system_instructions)
            .into_iter()
            .next()
            .unwrap_or_default();
    CustomProfileRow {
        name: profile.name.clone(),
        label: label.unwrap_or_else(|| profile.name.clone()),
        base_mode: profile.spec.mode.as_str().to_owned(),
        model_id: profile.spec.model_id.clone(),
        permission_mode: profile.spec.default_permission_mode,
        instruction_preview,
        is_active: profile.spec.profile_id == active_profile_id,
    }
}

/// What the user typed and did not save yet stays.
fn show_saved(
    draft: impl StorePath<Value = String>,
    saved: impl StorePath<Value = String>,
    now: String,
) {
    if draft.get_untracked() == saved.get_untracked() {
        draft.set(now.clone());
    }
    saved.set(now);
}

pub(in crate::app) fn collect_providers_sync_payload(
    harness: &LiliaHarnessRuntime,
) -> Result<ProvidersSyncPayload, String> {
    let providers = harness
        .list_provider_profiles()
        .map_err(|err| err.to_string())?;
    let rows = provider_rows_from_profiles(&providers);
    let env_rows = detected_env_rows_from_harness(&harness.detect_env_providers());
    let provider_ready = harness.has_registered_provider();
    let cfg = harness.load_web_search_config().unwrap_or_default();
    let has_key = harness.has_web_search_api_key(&cfg);
    Ok(ProvidersSyncPayload {
        rows,
        env_rows,
        provider_ready,
        web_search_cfg: Some((
            cfg.provider.as_str().to_owned(),
            cfg.endpoint_override.unwrap_or_default(),
            cfg.max_results.to_string(),
            cfg.max_results as u32,
            has_key,
        )),
    })
}

pub(in crate::app) fn apply_providers_sync_payload(
    store: Store<WorkbenchStore>,
    payload: ProvidersSyncPayload,
) {
    let settings = store.settings();
    if settings.providers().get_untracked() != payload.rows {
        settings.providers().set(payload.rows);
    }
    if settings.detected_env_providers().get_untracked() != payload.env_rows {
        settings.detected_env_providers().set(payload.env_rows);
    }
    if settings.provider_ready().get_untracked() != payload.provider_ready {
        settings.provider_ready().set(payload.provider_ready);
    }
    if let Some((provider, endpoint_override, max_str, _max_u32, has_key)) = payload.web_search_cfg
    {
        settings.web_search_api_key().set(String::new());
        if settings.web_search_provider().get_untracked() != provider {
            settings.web_search_provider().set(provider);
        }
        if settings.web_search_endpoint().get_untracked() != endpoint_override {
            settings.web_search_endpoint().set(endpoint_override);
        }
        if settings.web_search_max_results().get_untracked() != max_str {
            settings.web_search_max_results().set(max_str);
        }
        if settings.web_search_has_key().get_untracked() != has_key {
            settings.web_search_has_key().set(has_key);
        }
    }
}

fn resolve_search_credential_key(
    saved_cfg: &WebSearchConfig,
    provider_kind: WebSearchProviderKind,
) -> Option<String> {
    if saved_cfg.provider == provider_kind {
        saved_cfg
            .credential_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
            .or_else(|| provider_kind.default_credential_key().map(str::to_owned))
    } else {
        provider_kind.default_credential_key().map(str::to_owned)
    }
}

fn parse_custom_headers(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let pair = trimmed.split_once(':').or_else(|| trimmed.split_once('='));
        if let Some((k, v)) = pair {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map
}

fn format_custom_headers(headers: &BTreeMap<String, String>) -> String {
    headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn resolve_enabled_models(
    rows: &[DraftProviderModelRow],
) -> Result<(String, Vec<String>), DesktopError> {
    let mut models: Vec<String> = Vec::new();
    for row in rows.iter().filter(|row| row.enabled) {
        let trimmed = row.id.trim();
        if !trimmed.is_empty() && !models.iter().any(|m| m == trimmed) {
            models.push(trimmed.to_owned());
        }
    }
    let primary = models.first().cloned().ok_or_else(|| {
        DesktopError::Harness(HarnessError::Agent(String::from("请至少启用一个模型")))
    })?;
    Ok((primary, models))
}

fn collect_model_limits(
    rows: &[DraftProviderModelRow],
) -> Result<BTreeMap<String, LiliaModelLimits>, DesktopError> {
    let mut limits = BTreeMap::new();
    for row in rows.iter().filter(|row| row.enabled) {
        let parsed = row.limits().map_err(|_| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "模型 `{}` 的参数必须为大于 0 的整数词元数",
                row.id
            )))
        })?;
        if parsed != LiliaModelLimits::default() {
            limits.insert(row.id.trim().to_owned(), parsed);
        }
    }
    Ok(limits)
}

fn uuid_suffix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}
