mod capabilities;
mod memory_auto;
mod providers;
mod system;

use lilia_harness::{ConversationId, RuntimeIntrospection};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::messages::{DesktopMessage, SettingsMsg};
use crate::store::{
    ContextProviderRow, ConversationStoreStoreFields, LiveStreamStoreStoreFields, RuntimeScopeRow,
    RuntimeToolRow, SettingsEditor, SettingsSection, SettingsStoreStoreFields,
    ShellStoreStoreFields, TelemetrySnapshot, UserPluginRow, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, context_provider_rows_from_introspection,
    runtime_scope_rows_from_introspection, runtime_tool_rows_from_introspection,
    user_plugin_rows_from_summaries,
};

use super::file_dialog::FileDialogPurpose;
use super::{DesktopError, LiliaDesktopApp};

pub(in crate::app) use capabilities::{
    collect_mcp_elicitation_rows, collect_mcp_extras_and_elicitations, collect_mcp_server_rows,
};
pub(in crate::app) use memory_auto::{
    apply_m10_settings_payload, automation_row_from_spec, automation_run_row_from_record,
    collect_m10_settings_payload, memory_row_from_record,
};
pub(in crate::app) use providers::{
    apply_providers_sync_payload, collect_providers_sync_payload, custom_profile_row_from_named,
};
pub(in crate::app) use system::migration_run_row_from_record;

impl LiliaDesktopApp {
    pub(super) fn handle_settings_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: SettingsMsg,
    ) -> Result<(), DesktopError> {
        match message {
            SettingsMsg::SelectSettingsSection(section) => {
                self.select_settings_section(window_id, cx, section)
            }
            SettingsMsg::OpenEditor(editor) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    match editor {
                        SettingsEditor::None => {
                            store.settings().active_editor().set(SettingsEditor::None);
                        }
                        SettingsEditor::Mcp => {
                            Self::reset_mcp_form(store);
                            store.settings().active_editor().set(SettingsEditor::Mcp);
                        }
                        SettingsEditor::Skill => {
                            Self::reset_skill_form(store);
                            store.settings().active_editor().set(SettingsEditor::Skill);
                        }
                        SettingsEditor::Hook => {
                            Self::reset_hook_form(store);
                            store.settings().active_editor().set(SettingsEditor::Hook);
                        }
                        SettingsEditor::Profile => {
                            Self::reset_custom_profile_form(store);
                            store
                                .settings()
                                .active_editor()
                                .set(SettingsEditor::Profile);
                        }
                        SettingsEditor::PermissionRule => {
                            Self::reset_permission_rule_form(store);
                            store
                                .settings()
                                .active_editor()
                                .set(SettingsEditor::PermissionRule);
                        }
                        SettingsEditor::Memory => {
                            Self::clear_memory_draft(store);
                            store.settings().active_editor().set(SettingsEditor::Memory);
                        }
                        SettingsEditor::Automation => {
                            Self::clear_automation_draft(store);
                            store
                                .settings()
                                .active_editor()
                                .set(SettingsEditor::Automation);
                        }
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::CloseEditor => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    match store.settings().active_editor().get_untracked() {
                        SettingsEditor::None => {}
                        SettingsEditor::Mcp => Self::reset_mcp_form(store),
                        SettingsEditor::Skill => Self::reset_skill_form(store),
                        SettingsEditor::Hook => Self::reset_hook_form(store),
                        SettingsEditor::Profile => Self::reset_custom_profile_form(store),
                        SettingsEditor::PermissionRule => Self::reset_permission_rule_form(store),
                        SettingsEditor::Memory => Self::clear_memory_draft(store),
                        SettingsEditor::Automation => Self::clear_automation_draft(store),
                    }
                    store.settings().active_editor().set(SettingsEditor::None);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetCapabilitiesSubtab(subtab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .capabilities_subtab()
                        .set(subtab.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetMemoryAutoSubtab(subtab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .memory_auto_subtab()
                        .set(subtab.to_owned());
                    if subtab == "memories" {
                        self.sync_active_project_memory_ids(session.store);
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetAdvancedSubtab(subtab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    store.settings().advanced_subtab().set(subtab.to_owned());
                    if subtab == "telemetry" {
                        self.sync_telemetry_extras(store);
                        let _ = self.sync_system_diagnostics(window_id, cx);
                    }
                    let _ = cx.flush_reactive();
                    if subtab == "worktrees" {
                        return self.handle_workplace_message(
                            window_id,
                            cx,
                            context,
                            crate::messages::WorkplaceMsg::LoadWorktrees,
                        );
                    }
                }
                Ok(())
            }
            SettingsMsg::ToggleProviderAdvanced => {
                if let Some(session) = self.windows.get(&window_id) {
                    let adv = session.store.settings().provider_advanced_open();
                    adv.set(!adv.get_untracked());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ApplyProviderPreset(preset) => {
                self.apply_provider_preset(window_id, cx, &preset)
            }
            SettingsMsg::SetDraftProtocolFamily(protocol) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_protocol_family()
                        .set(protocol);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::RefreshRuntime => self.refresh_runtime(window_id, cx),
            SettingsMsg::ScaffoldPlugin => self.scaffold_plugin(window_id, cx),
            SettingsMsg::ValidatePlugin(plugin_id) => {
                self.validate_plugin(window_id, cx, &plugin_id)
            }
            SettingsMsg::ReloadPlugin(plugin_id) => self.reload_plugin(window_id, cx, &plugin_id),
            SettingsMsg::SaveProviderProfile => self.save_provider_profile(window_id, cx),
            SettingsMsg::EditProviderProfile(provider_id) => {
                self.edit_provider_profile(window_id, cx, &provider_id)
            }
            SettingsMsg::TestProviderConnection(target_id) => match context {
                Some(ctx) => self.start_test_provider_connection(window_id, cx, ctx, target_id),
                None => Ok(()),
            },
            SettingsMsg::ProviderConnectionTested { label, result } => {
                self.handle_provider_connection_tested(window_id, cx, &label, result)
            }
            SettingsMsg::FetchProviderModels => {
                self.start_fetch_provider_models(window_id, cx, context)
            }
            SettingsMsg::ProviderModelsLoaded { result } => {
                self.handle_provider_models_loaded(window_id, cx, result)
            }
            SettingsMsg::ImportEnvProvider(env_var) => {
                self.import_env_provider(window_id, cx, &env_var)
            }
            SettingsMsg::ResetProviderForm => self.reset_provider_form(window_id, cx),
            SettingsMsg::SetDraftMcpTransport(transport) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_mcp_transport()
                        .set(transport.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SaveMcpServer => self.save_mcp_server(window_id, cx),
            SettingsMsg::EditMcpServer { name, scope } => {
                self.edit_mcp_server_in_scope(window_id, cx, &name, &scope)
            }
            SettingsMsg::CancelEditMcpServer => self.cancel_edit_mcp_server(window_id, cx),
            SettingsMsg::ToggleMcpServer {
                name,
                scope,
                enabled,
            } => self.toggle_mcp_server(window_id, cx, &name, &scope, enabled),
            SettingsMsg::ReconnectMcpServer(name) => {
                self.reconnect_mcp_server(window_id, cx, &name)
            }
            SettingsMsg::OAuthLoginMcpServer { name, scope } => {
                self.oauth_login_mcp_server(window_id, cx, &name, &scope)
            }
            SettingsMsg::SetDraftHookEvent(event) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_hook_event()
                        .set(event.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SaveHookRule => self.save_hook_rule(window_id, cx),
            SettingsMsg::EditHookRule { id, scope } => {
                self.edit_hook_rule(window_id, cx, &id, &scope)
            }
            SettingsMsg::CancelEditHookRule => self.cancel_edit_hook_rule(window_id, cx),
            SettingsMsg::ToggleHookRule { id, scope, enabled } => {
                self.toggle_hook_rule(window_id, cx, &id, &scope, enabled)
            }
            SettingsMsg::CreateGlobalSkill => self.create_global_skill_action(window_id, cx),
            SettingsMsg::EditGlobalSkill(name) => {
                self.edit_global_skill_action(window_id, cx, &name)
            }
            SettingsMsg::CancelEditGlobalSkill => {
                self.cancel_edit_global_skill_action(window_id, cx)
            }
            SettingsMsg::PreviewSkill { name, source } => {
                self.preview_skill_action(window_id, cx, &name, &source)
            }
            SettingsMsg::CloseSkillPreview => self.close_skill_preview_action(window_id, cx),
            SettingsMsg::SelectWebSearchProvider(provider) => {
                self.select_web_search_provider(window_id, cx, &provider)
            }
            SettingsMsg::SetWebSearchMaxResults(value) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.settings().web_search_max_results().set(value);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SaveWebSearchConfig => self.save_web_search_config_action(window_id, cx),
            SettingsMsg::ClearWebSearchApiKey => self.clear_web_search_api_key(window_id, cx),
            SettingsMsg::SetDraftPluginKind(kind) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_plugin_kind()
                        .set(kind.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetDraftMemoryScope(scope) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_memory_scope()
                        .set(scope.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SaveMemory => self.save_memory_action(window_id, cx),
            SettingsMsg::EditMemory(id) => self.edit_memory_action(window_id, cx, &id),
            SettingsMsg::CancelEditMemory => self.cancel_edit_memory_action(window_id, cx),
            SettingsMsg::SaveAutomation => self.save_automation_action(window_id, cx),
            SettingsMsg::EditAutomation(id) => self.edit_automation_action(window_id, cx, &id),
            SettingsMsg::CancelEditAutomation => self.cancel_edit_automation_action(window_id, cx),
            SettingsMsg::ToggleAutomation { id, enabled } => {
                self.toggle_automation_action(window_id, cx, &id, enabled)
            }
            SettingsMsg::RunAutomationNow(id) => {
                self.run_automation_now_action(window_id, cx, context, &id)
            }
            SettingsMsg::ManualAutomationRunCompleted { id, name, result } => {
                self.handle_manual_automation_run_completed(window_id, cx, &id, &name, result)
            }
            SettingsMsg::AutomationTickCompleted { runs, error } => {
                self.handle_automation_tick_completed(window_id, cx, runs, error)
            }
            SettingsMsg::SetDraftProfileBaseMode(mode) => {
                self.set_draft_profile_base_mode_action(window_id, cx, mode)
            }
            SettingsMsg::SaveCustomProfile => self.save_custom_profile_action(window_id, cx),
            SettingsMsg::EditCustomProfile(name) => {
                self.edit_custom_profile_action(window_id, cx, &name)
            }
            SettingsMsg::CancelEditCustomProfile => {
                self.cancel_edit_custom_profile_action(window_id, cx)
            }
            SettingsMsg::ActivateCustomProfile(name) => {
                self.activate_custom_profile_action(window_id, cx, &name)
            }
            SettingsMsg::DeactivateCustomProfile => {
                self.deactivate_custom_profile_action(window_id, cx)
            }
            SettingsMsg::SetDraftLegacyDbPath(path) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let settings = session.store.settings();
                    if settings.draft_legacy_db_path().get_untracked() != path {
                        settings.draft_legacy_db_path().set(path);
                        settings.legacy_preview_ready().set(false);
                        settings.legacy_preview_summary().set(String::new());
                        settings.legacy_preview_warnings().set(String::new());
                        let _ = cx.flush_reactive();
                    }
                }
                Ok(())
            }
            SettingsMsg::PickLegacyDbFile => {
                if context.is_some() {
                    self.request_file_dialog(window_id, FileDialogPurpose::LegacyDatabase);
                }
                Ok(())
            }
            SettingsMsg::LegacyDbPicked(path) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.settings().draft_legacy_db_path().set(path);
                }
                self.preview_legacy_import_action(window_id, cx)
            }
            SettingsMsg::PreviewLegacyImport => self.preview_legacy_import_action(window_id, cx),
            SettingsMsg::ExecuteLegacyImport => self.execute_legacy_import_action(window_id, cx),
            SettingsMsg::PluginOperationCompleted {
                toast_tone,
                toast_msg,
                introspection,
                error,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if let Some(intro) = introspection {
                        Self::apply_runtime_introspection(store, &intro);
                    }
                    let _ = self.sync_extensions_config_lightweight(store);
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else if !toast_msg.is_empty() {
                        self.show_toast(store, toast_tone, toast_msg);
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::McpRowsLoaded {
                rows,
                toast,
                clear_draft,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    let settings = store.settings();
                    if clear_draft {
                        Self::reset_mcp_form_fields(store);
                    }
                    if settings.mcp_servers().get_untracked() != rows {
                        settings.mcp_servers().set(rows);
                    }
                    if let Some((tone, msg)) = toast {
                        self.show_toast(store, tone, msg);
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ProvidersSynced {
                payload,
                toast,
                reset_form,
                error,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    apply_providers_sync_payload(store, *payload);
                    self.sync_permission_rules(store);
                    let _ = self.sync_runtime_introspection(store);
                    self.sync_telemetry_extras(store);
                    let settings = store.settings();
                    let draft_clean = !settings.provider_draft_open().get_untracked()
                        || (!settings.editing_provider_id().get_untracked().is_empty()
                            && crate::store::provider_draft_snapshot(store)
                                == settings.draft_provider_baseline().get_untracked());
                    if reset_form || draft_clean {
                        let _ = self.reload_provider_selection(store);
                    }
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else if let Some((tone, msg)) = toast {
                        self.show_toast(store, tone, msg);
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::LegacyImportPreviewReady { result } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    let settings = store.settings();
                    match result {
                        Ok((summary, warnings)) => {
                            settings.legacy_preview_ready().set(true);
                            settings.legacy_preview_summary().set(summary);
                            settings.legacy_preview_warnings().set(warnings);
                            self.show_toast(store, "info", "预览完成，请确认后执行导入");
                        }
                        Err(err) => {
                            self.show_toast(store, "error", err);
                        }
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::LegacyImportCompleted { result } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    match result {
                        Ok((msg, m10)) => {
                            store.settings().legacy_preview_ready().set(false);
                            self.sync_store_from_harness(store, None, None, Some(msg.clone()))?;
                            apply_m10_settings_payload(store, *m10);
                            self.show_toast(store, "success", msg);
                            self.sync_breadcrumb(window_id, cx)?;
                        }
                        Err(err) => {
                            self.show_toast(store, "error", err);
                        }
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::M10SettingsLoaded(payload) => {
                if let Some(session) = self.windows.get(&window_id) {
                    apply_m10_settings_payload(session.store, *payload);
                    self.sync_active_project_memory_ids(session.store);
                    self.sync_automation_extra_maps(session.store);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::PluginScaffoldCompleted {
                toast_msg,
                introspection,
                error,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if let Some(intro) = introspection {
                        Self::apply_runtime_introspection(store, &intro);
                    }
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else {
                        let settings = store.settings();
                        settings.draft_plugin_id().set(String::new());
                        settings.draft_plugin_name().set(String::new());
                        settings.draft_plugin_description().set(String::new());
                        settings.draft_plugin_kind().set(String::from("rust_crate"));
                        if !toast_msg.is_empty() {
                            self.show_toast(store, "success", toast_msg);
                        }
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::M10OperationCompleted {
                payload,
                toast,
                clear_memory_draft,
                clear_automation_draft,
                refresh_scheduler,
                error,
            } => {
                if refresh_scheduler {
                    self.refresh_automation_scheduler();
                }
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    apply_m10_settings_payload(store, *payload);
                    self.sync_active_project_memory_ids(store);
                    self.sync_automation_extra_maps(store);
                    if clear_memory_draft {
                        Self::clear_memory_draft(store);
                    }
                    if clear_automation_draft {
                        Self::clear_automation_draft(store);
                    }
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else if let Some((tone, msg)) = toast {
                        self.show_toast(store, tone, msg);
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::RemoteSynced {
                status,
                keep_awake_changed,
                host_enabled_changed,
                toast,
                error,
            } => {
                if let Some(next) = host_enabled_changed {
                    self.sync_tray_remote_host_enabled(next);
                }
                if let Some(next) = keep_awake_changed {
                    self.set_keep_awake_active(next);
                    self.sync_tray_keep_awake_checked(next);
                }
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if let Some(status) = status.as_ref() {
                        Self::apply_remote_status(store, status);
                    }
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else if let Some((tone, msg)) = toast {
                        self.show_toast(store, tone, msg);
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::CopyRemotePairingUri => self.copy_remote_pairing_uri(window_id, cx),
            SettingsMsg::RemoteToggleRequireHmac => self.remote_toggle_require_hmac(window_id, cx),
            SettingsMsg::RemoteRequireHmacSynced {
                require_hmac,
                toast,
                error,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if let Some(val) = require_hmac {
                        store.settings().remote_require_hmac().set(val);
                    }
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else if let Some((tone, msg)) = toast {
                        self.show_toast(store, tone, msg);
                    }
                    let _ = cx.flush_reactive();
                    let _ = self.sync_window_toast(window_id, cx);
                }
                Ok(())
            }
            SettingsMsg::OpenLiliaHomeDir => self.open_lilia_home_dir(window_id, cx),
            SettingsMsg::AddDraftProviderModel(model) => {
                self.add_draft_provider_model(window_id, cx, &model)
            }
            SettingsMsg::ToggleDraftProviderModel(model) => {
                self.toggle_draft_provider_model(window_id, cx, &model)
            }
            SettingsMsg::SetDraftDefaultModel(model) => {
                self.set_draft_default_model(window_id, cx, &model)
            }
            SettingsMsg::OpenProviderCatalog(open) => {
                self.open_provider_catalog(window_id, cx, open)
            }
            SettingsMsg::AddPermissionRule => self.add_permission_rule_action(window_id, cx),
            SettingsMsg::RemovePermissionRule(rule_id) => {
                self.remove_permission_rule_action(window_id, cx, &rule_id)
            }
            SettingsMsg::SetDraftMcpScope(scope) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_mcp_scope()
                        .set(scope.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetDraftHookScope(scope) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_hook_scope()
                        .set(scope.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetDraftSkillScope(scope) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_skill_scope()
                        .set(scope.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::EditSkill { name, source } => {
                self.edit_skill_action(window_id, cx, &name, &source)
            }
            SettingsMsg::UnloadPlugin(plugin_id) => {
                self.unload_plugin_action(window_id, cx, &plugin_id)
            }
            SettingsMsg::DeletePlugin(plugin_id) => {
                self.delete_plugin_action(window_id, cx, &plugin_id)
            }
            SettingsMsg::SetMemoryFilterScope(scope) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    store.settings().memory_scope_filter().set(scope.to_owned());
                    if scope == "project" {
                        self.sync_active_project_memory_ids(store);
                    }
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetMemorySearchQuery(query) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.settings().memory_search_query().set(query);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetDraftAutomationScheduleKind(kind) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_automation_schedule_kind()
                        .set(kind.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ClearDraftAutomationTimezone => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_automation_timezone()
                        .set(String::new());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetDraftAutomationPermissionMode(mode) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_automation_permission_mode()
                        .set(mode.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetDraftAutomationProject(project_id) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_automation_project_id()
                        .set(project_id);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::OpenAutomationRunConversation(conversation_id) => {
                self.open_automation_run_conversation_action(window_id, cx, &conversation_id)
            }
            SettingsMsg::EditPermissionRule(rule_id) => {
                self.edit_permission_rule_action(window_id, cx, &rule_id)
            }
            SettingsMsg::CancelEditPermissionRule => {
                self.cancel_edit_permission_rule_action(window_id, cx)
            }
            SettingsMsg::TogglePermissionRule { id, enabled } => {
                self.toggle_permission_rule_action(window_id, cx, &id, enabled)
            }
            SettingsMsg::SetDraftProfileDefaultPermissionMode(mode) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_profile_default_permission_mode()
                        .set(mode);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ToggleDraftProfileContextProvider(provider_id) => {
                self.toggle_draft_profile_context_provider_action(window_id, cx, &provider_id)
            }
            SettingsMsg::ToggleMcpStderr(key) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .expanded_mcp_stderr()
                        .update(|list| {
                            if let Some(pos) = list.iter().position(|item| item == &key) {
                                list.remove(pos);
                            } else {
                                list.push(key);
                            }
                        });
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ToggleMcpCatalog(key) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .expanded_mcp_catalog()
                        .update(|list| {
                            if let Some(pos) = list.iter().position(|item| item == &key) {
                                list.remove(pos);
                            } else {
                                list.push(key);
                            }
                        });
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ImportClaudeDesktopMcp => {
                self.import_claude_desktop_mcp_action(window_id, cx)
            }
            SettingsMsg::SetMcpElicitationInput { key, value } => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .mcp_elicitation_inputs()
                        .update(|map| {
                            map.insert(key, value);
                        });
                }
                Ok(())
            }
            SettingsMsg::SetMcpElicitationField { key, field, value } => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .mcp_elicitation_field_values()
                        .update(|map| {
                            map.entry(key).or_default().insert(field, value);
                        });
                }
                Ok(())
            }
            SettingsMsg::RespondMcpElicitation {
                key,
                server_name,
                request_id_json,
                action,
            } => self.respond_mcp_elicitation_action(
                window_id,
                cx,
                &key,
                &server_name,
                &request_id_json,
                &action,
            ),
            SettingsMsg::McpExtrasSynced {
                extras,
                elicitations,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    let settings = store.settings();
                    if settings.mcp_extras().get_untracked() != extras {
                        settings.mcp_extras().set(extras);
                    }
                    self.apply_mcp_elicitations_update(window_id, store, elicitations);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::McpElicitationsSynced(elicitations) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    self.apply_mcp_elicitations_update(window_id, store, elicitations);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::McpElicitationResponded {
                key,
                server_name,
                action,
                extras,
                elicitations,
                error,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    let settings = store.settings();
                    settings.mcp_extras().set(extras);
                    settings.mcp_elicitations().set(elicitations);
                    settings.mcp_elicitation_inputs().update(|m| {
                        m.remove(&key);
                    });
                    settings.mcp_elicitation_field_values().update(|m| {
                        m.remove(&key);
                    });
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else {
                        self.show_toast(
                            store,
                            "info",
                            match action.as_str() {
                                "accept" => format!("已响应 MCP 服务 `{server_name}` 的请求"),
                                "decline" => format!("已拒绝 MCP 服务 `{server_name}` 的请求"),
                                _ => format!("已取消 MCP 服务 `{server_name}` 的请求"),
                            },
                        );
                    }
                    let _ = self.sync_window_toast(window_id, cx);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ClaudeDesktopMcpImported {
                rows,
                extras,
                elicitations,
                introspection,
                count,
                diagnostics,
                error,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    let settings = store.settings();
                    if settings.mcp_servers().get_untracked() != rows {
                        settings.mcp_servers().set(rows);
                    }
                    settings.mcp_extras().set(extras);
                    self.apply_mcp_elicitations_update(window_id, store, elicitations);
                    if let Some(intro) = introspection {
                        Self::apply_runtime_introspection(store, &intro);
                    }
                    let _ = self.sync_extensions_config_lightweight(store);
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else if let Some(diag) = diagnostics {
                        self.show_toast(store, if count > 0 { "success" } else { "info" }, diag);
                    } else {
                        self.show_toast(
                            store,
                            if count > 0 { "success" } else { "info" },
                            if count > 0 {
                                format!("已从 Claude Desktop 导入 {count} 个 MCP 服务")
                            } else {
                                String::from("Claude Desktop 配置中未发现可导入的 MCP 服务")
                            },
                        );
                    }
                    let _ = self.sync_window_toast(window_id, cx);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ToggleSkillEnabled { name, enabled } => {
                self.toggle_skill_enabled_action(window_id, cx, &name, enabled)
            }
            SettingsMsg::DeleteSkillInScope { name, source } => {
                self.delete_skill_in_scope_action(window_id, cx, &name, &source)
            }
            SettingsMsg::SetDraftHookMatcherKind(kind) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_hook_matcher_kind()
                        .set(kind.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::TestHookDryRun => self.test_hook_dry_run_action(window_id, cx),
            SettingsMsg::HookDryRunCompleted {
                ok,
                matched,
                summary,
                error,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    let settings = store.settings();
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                    } else {
                        settings.hook_dry_run_ok().set(ok);
                        settings.hook_dry_run_summary().set(summary);
                        self.show_toast(
                            store,
                            if matched { "success" } else { "info" },
                            if matched {
                                "Hook 测试命中"
                            } else {
                                "Hook 测试未命中当前样例工具"
                            },
                        );
                    }
                    let _ = self.sync_window_toast(window_id, cx);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::SetDraftHookKind(kind) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_hook_kind()
                        .set(kind.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ToggleCommandIsolation(enabled) => {
                self.update_command_isolation(window_id, cx, |prefs| prefs.enabled = enabled)
            }
            SettingsMsg::ToggleCommandIsolationNetwork(allowed) => {
                self.update_command_isolation(window_id, cx, |prefs| {
                    prefs.network_allowed = allowed
                })
            }
            SettingsMsg::SaveCommandIsolationPaths => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                let raw = store
                    .settings()
                    .draft_isolation_writable_paths()
                    .get_untracked();
                self.update_command_isolation(window_id, cx, |prefs| {
                    prefs.writable_paths = raw
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(std::path::PathBuf::from)
                        .collect();
                })?;
                self.show_toast(store, "success", "已保存可写目录");
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                Ok(())
            }
            SettingsMsg::ToggleDraftHookTestExecute(execute) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .settings()
                        .draft_hook_test_execute()
                        .set(execute);
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            SettingsMsg::ImportClaudeSettingsHooks => {
                self.import_claude_settings_hooks_action(window_id, cx)
            }
            SettingsMsg::SaveRemotePcName => self.save_remote_pc_name_action(window_id, cx),
            SettingsMsg::SaveRemotePort => self.save_remote_port_action(window_id, cx),
            SettingsMsg::ToggleAutostart(enabled) => {
                self.toggle_autostart_action(window_id, cx, enabled)
            }
            SettingsMsg::CheckForUpdates => self.check_for_updates_action(window_id, cx),
            SettingsMsg::UpdateCheckCompleted(outcome) => {
                self.handle_update_check_completed(window_id, cx, outcome)
            }
            SettingsMsg::OpenUpdateReleaseUrl(url) => {
                self.open_update_release_url_action(window_id, cx, &url)
            }
            SettingsMsg::RefreshKeyringStatus => self.sync_system_diagnostics(window_id, cx),
            SettingsMsg::TogglePromptPreview => {
                if let Some(session) = self.windows.get(&window_id) {
                    let expanded = session
                        .store
                        .settings()
                        .prompt_preview_expanded()
                        .get_untracked();
                    session
                        .store
                        .settings()
                        .prompt_preview_expanded()
                        .set(!expanded);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            SettingsMsg::SystemDiagnosticsSynced {
                autostart_enabled,
                autostart_error,
                keyring_status,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    Self::apply_system_diagnostics(
                        session.store,
                        autostart_enabled,
                        autostart_error,
                        keyring_status,
                    );
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
        }
    }

    fn sync_extensions_config_lightweight(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let workspace = self.active_project_root(store)?;
        let guard = self.harness_read();
        guard.set_active_workspace_root(workspace);
        drop(guard);
        let settings = store.settings();
        let (hooks, hook_extras) = self.load_hook_rule_rows_and_extras();
        if settings.hook_rules().get_untracked() != hooks {
            settings.hook_rules().set(hooks);
        }
        if settings.hook_extras().get_untracked() != hook_extras {
            settings.hook_extras().set(hook_extras);
        }
        self.sync_skills_from_report(store);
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let workspace = self.active_project_root(store)?;
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                guard.set_active_workspace_root(workspace);
                let introspection = guard.inspect_runtime().ok();
                let mcp_rows = collect_mcp_server_rows(&guard);
                let (extras, elicitations) = collect_mcp_extras_and_elicitations(&guard);
                drop(guard);
                dispatch_ctx.dispatch(
                    SettingsMsg::McpExtrasSynced {
                        extras,
                        elicitations,
                    }
                    .into(),
                );
                dispatch_ctx.dispatch(
                    SettingsMsg::McpRowsLoaded {
                        rows: mcp_rows,
                        toast: None,
                        clear_draft: false,
                    }
                    .into(),
                );
                dispatch_ctx.dispatch(
                    SettingsMsg::PluginOperationCompleted {
                        toast_tone: "info",
                        toast_msg: String::from("已刷新运行环境与扩展配置"),
                        introspection,
                        error: None,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let introspection = self.harness_read().inspect_runtime()?;
        Self::apply_runtime_introspection(store, &introspection);
        self.sync_extensions_config(store)?;
        self.show_toast(store, "info", "已刷新运行环境与扩展配置");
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
        let shell = store.shell();
        let settings = store.settings();
        if shell.active_tab().get_untracked() != WorkbenchTab::Settings {
            shell.active_tab().set(WorkbenchTab::Settings);
        }
        if settings.active_settings_section().get_untracked() != section {
            settings.active_settings_section().set(section);
        }
        if settings.active_editor().get_untracked() != SettingsEditor::None {
            settings.active_editor().set(SettingsEditor::None);
        }
        if !shell.activity_focus_id().get_untracked().is_empty() {
            shell.activity_focus_id().set(String::new());
        }
        self.sync_permission_rules(store);
        if section == SettingsSection::Providers && !settings.provider_draft_open().get_untracked()
        {
            let _ = self.reload_provider_selection(store);
        }
        if section == SettingsSection::MemoryAutomations {
            self.sync_active_project_memory_ids(store);
        }
        if section == SettingsSection::Advanced {
            self.sync_telemetry_extras(store);
            let _ = self.sync_system_diagnostics(window_id, cx);
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.sync_remote(store)?;
            let needs_extensions = matches!(
                section,
                SettingsSection::Capabilities | SettingsSection::Advanced
            );
            let workspace = self.active_project_root(store)?;
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                guard.set_active_workspace_root(workspace);
                if let Ok(providers) = collect_providers_sync_payload(&guard) {
                    dispatch_ctx.dispatch(
                        SettingsMsg::ProvidersSynced {
                            payload: Box::new(providers),
                            toast: None,
                            reset_form: false,
                            error: None,
                        }
                        .into(),
                    );
                }
                let m10 = collect_m10_settings_payload(&guard);
                dispatch_ctx.dispatch(SettingsMsg::M10SettingsLoaded(Box::new(m10)).into());
                if needs_extensions {
                    let mcp_rows = collect_mcp_server_rows(&guard);
                    let (extras, elicitations) = collect_mcp_extras_and_elicitations(&guard);
                    let introspection = guard.inspect_runtime().ok();
                    dispatch_ctx.dispatch(
                        SettingsMsg::McpExtrasSynced {
                            extras,
                            elicitations,
                        }
                        .into(),
                    );
                    dispatch_ctx.dispatch(
                        SettingsMsg::McpRowsLoaded {
                            rows: mcp_rows,
                            toast: None,
                            clear_draft: false,
                        }
                        .into(),
                    );
                    if introspection.is_some() {
                        dispatch_ctx.dispatch(
                            SettingsMsg::PluginOperationCompleted {
                                toast_tone: "info",
                                toast_msg: String::new(),
                                introspection,
                                error: None,
                            }
                            .into(),
                        );
                    }
                } else {
                    let elicitations = collect_mcp_elicitation_rows(&guard);
                    dispatch_ctx.dispatch(SettingsMsg::McpElicitationsSynced(elicitations).into());
                }
            });
            self.sync_breadcrumb(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        self.sync_providers(store)?;
        self.sync_remote(store)?;
        self.sync_web_search(store);
        self.sync_custom_profiles(store);
        self.sync_m10_settings_data(store);
        if matches!(
            section,
            SettingsSection::Capabilities
                | SettingsSection::Advanced
                | SettingsSection::Permissions
        ) {
            self.sync_runtime_introspection(store)?;
            self.sync_extensions_config(store)?;
        }
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn sync_runtime_introspection(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let active_conversation = lilia_harness::ConversationId::new(
            store
                .shell()
                .active_conversation_id()
                .get_untracked()
                .as_str(),
        )
        .ok();
        let (introspection, prompt_inspection) = {
            let guard = self.harness_read();
            let introspection = guard.inspect_runtime().map_err(DesktopError::from)?;
            let prompt_inspection = guard.inspect_prompt_assembly(active_conversation.as_ref());
            (introspection, prompt_inspection)
        };
        Self::apply_runtime_introspection(store, &introspection);
        Self::apply_prompt_assembly_inspection(store, &prompt_inspection);
        Ok(())
    }

    pub(super) fn apply_prompt_assembly_inspection(
        store: Store<WorkbenchStore>,
        inspection: &lilia_harness::PromptAssemblyInspection,
    ) {
        let settings = store.settings();
        if settings.prompt_model_id().get_untracked() != inspection.model_id {
            settings.prompt_model_id().set(inspection.model_id.clone());
        }
        if settings.prompt_model_family().get_untracked() != inspection.model_family_label {
            settings
                .prompt_model_family()
                .set(inspection.model_family_label.clone());
        }
        if settings.prompt_prefix_hash().get_untracked() != inspection.prefix_hash {
            settings
                .prompt_prefix_hash()
                .set(inspection.prefix_hash.clone());
        }
        if settings.prompt_prefix_tokens().get_untracked() != inspection.estimated_prefix_tokens {
            settings
                .prompt_prefix_tokens()
                .set(inspection.estimated_prefix_tokens);
        }
        if settings.prompt_tool_tokens().get_untracked() != inspection.estimated_tool_tokens {
            settings
                .prompt_tool_tokens()
                .set(inspection.estimated_tool_tokens);
        }
        if settings.prompt_plan_mode_active().get_untracked() != inspection.plan_mode_active {
            settings
                .prompt_plan_mode_active()
                .set(inspection.plan_mode_active);
        }
        let rows = Self::prompt_layer_rows_from_inspection(inspection);
        if settings.prompt_layers().get_untracked() != rows {
            settings.prompt_layers().set(rows);
        }
    }

    pub(in crate::app) fn prompt_layer_rows_from_inspection(
        inspection: &lilia_harness::PromptAssemblyInspection,
    ) -> Vec<crate::store::PromptLayerRow> {
        inspection
            .layers
            .iter()
            .map(|layer| crate::store::PromptLayerRow {
                segment_id: layer.segment_id.clone(),
                label: layer.label.clone(),
                placement: layer.placement.clone(),
                estimated_tokens: layer.estimated_tokens,
                content: layer.content.clone(),
            })
            .collect()
    }

    pub(super) fn apply_runtime_introspection(
        store: Store<WorkbenchStore>,
        introspection: &RuntimeIntrospection,
    ) {
        let settings = store.settings();
        if settings.runtime_active_mode().get_untracked() != introspection.active_mode {
            settings
                .runtime_active_mode()
                .set(introspection.active_mode.clone());
        }
        let scopes: Vec<RuntimeScopeRow> = runtime_scope_rows_from_introspection(introspection);
        if settings.runtime_scopes().get_untracked() != scopes {
            settings.runtime_scopes().set(scopes);
        }
        let tools: Vec<RuntimeToolRow> = runtime_tool_rows_from_introspection(introspection);
        if settings.runtime_tools().get_untracked() != tools {
            settings.runtime_tools().set(tools);
        }
        let context_providers: Vec<ContextProviderRow> =
            context_provider_rows_from_introspection(introspection);
        if settings.runtime_context_providers().get_untracked() != context_providers {
            settings.runtime_context_providers().set(context_providers);
        }
        let user_plugins: Vec<UserPluginRow> =
            user_plugin_rows_from_summaries(&introspection.user_plugins);
        if settings.user_plugins().get_untracked() != user_plugins {
            settings.user_plugins().set(user_plugins);
        }
    }

    pub(in crate::app) fn apply_mcp_elicitations_update(
        &mut self,
        _window_id: WindowId,
        store: Store<WorkbenchStore>,
        mut elicitations: Vec<crate::store::McpElicitationRow>,
    ) {
        let settings = store.settings();
        let prev = settings.mcp_elicitations().get_untracked();
        let running_conversation = {
            let active = store.shell().active_conversation_id().get_untracked();
            let generating = store
                .conversation()
                .live()
                .generating_conversation_ids()
                .get_untracked();
            if !active.is_empty() && generating.iter().any(|id| id == &active) {
                active
            } else {
                generating.last().cloned().unwrap_or_default()
            }
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut timed_out = Vec::new();
        for row in &mut elicitations {
            if let Some(existing) = prev.iter().find(|p| p.key == row.key) {
                row.received_at_ms = existing.received_at_ms;
                row.target_conversation_id = existing.target_conversation_id.clone();
            } else if !running_conversation.is_empty() && row.target_conversation_id.is_empty() {
                row.target_conversation_id = running_conversation.clone();
            }
            if row.received_at_ms > 0 && now_ms.saturating_sub(row.received_at_ms) >= 180_000 {
                timed_out.push((row.server_name.clone(), row.request_id_json.clone()));
            }
        }
        if !timed_out.is_empty() {
            elicitations.retain(|row| {
                row.received_at_ms == 0 || now_ms.saturating_sub(row.received_at_ms) < 180_000
            });
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                for (srv, id_json) in timed_out {
                    if let Ok(req_id) = serde_json::from_str::<serde_json::Value>(&id_json) {
                        let _ = guard.respond_mcp_elicitation(&srv, req_id, "cancel", None);
                    }
                }
            });
        }
        if prev != elicitations {
            let prev_keys: std::collections::HashSet<&str> =
                prev.iter().map(|r| r.key.as_str()).collect();
            let newly_added = elicitations
                .iter()
                .find(|r| !prev_keys.contains(r.key.as_str()));
            if let Some(new_req) = newly_added {
                self.show_toast(
                    store,
                    "warning",
                    format!(
                        "MCP 服务 `{}` 需要确认或输入：{}",
                        new_req.server_name, new_req.message
                    ),
                );
                if !self.ui.window_focused {
                    let title = format!("MCP 服务 {} 等待确认", new_req.server_name);
                    let body = new_req.message.clone();
                    let _ = lilia_platform::send_desktop_notification_with_tag(
                        &title,
                        &body,
                        Some(&new_req.key),
                    );
                }
            }
            settings.mcp_elicitations().set(elicitations);
        }
    }

    pub(super) fn sync_telemetry_extras(&self, store: Store<WorkbenchStore>) {
        let conversation_id_str = store.shell().active_conversation_id().get_untracked();
        let active_conversation_id = (!conversation_id_str.trim().is_empty())
            .then(|| ConversationId::new(conversation_id_str).ok())
            .flatten();
        let view = active_conversation_id
            .as_ref()
            .and_then(|tid| self.harness_read().conversation_trajectory(tid).ok());
        crate::app::workbench::apply_conversation_telemetry_to_store(store, view.as_ref());
        let snap = TelemetrySnapshot::from_view(view.as_ref());
        let prompt_inspection = self
            .harness_read()
            .inspect_prompt_assembly(active_conversation_id.as_ref());
        Self::apply_prompt_assembly_inspection(store, &prompt_inspection);
        let settings = store.settings();
        if settings.estimated_cost_label().get_untracked() != snap.estimated_cost_label {
            settings
                .estimated_cost_label()
                .set(snap.estimated_cost_label);
        }
        if settings.context_utilization_label().get_untracked() != snap.context_utilization_label {
            settings
                .context_utilization_label()
                .set(snap.context_utilization_label);
        }
        if settings.context_utilization_bp().get_untracked() != snap.context_utilization_bp {
            settings
                .context_utilization_bp()
                .set(snap.context_utilization_bp);
        }
    }
}
