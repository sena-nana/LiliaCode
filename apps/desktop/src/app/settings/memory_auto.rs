use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use lilia_harness::{
    AutomationRunRecord, AutomationRunStatus, AutomationSpec, ConversationId, HarnessError,
    LiliaHarnessRuntime, LiliaPermissionMode, MemoryRecord, MemoryScope, MemorySource,
    ProductWorkflowRunStatus, SaveAutomationInput, SaveMemoryInput,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::{DesktopError, LiliaDesktopApp, compute_next_automation_wakeup_from_specs};
use crate::messages::{DesktopMessage, M10SettingsPayload, SettingsMsg};
use crate::store::{
    AutomationItemRow, AutomationRunRow, ComposerStoreStoreFields, ConversationStoreStoreFields,
    CustomProfileRow, MemoryItemRow, SettingsEditor, SettingsStoreStoreFields,
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};

use super::migration_run_row_from_record;
use super::providers::custom_profile_row_from_named;

impl LiliaDesktopApp {
    pub(in crate::app) fn sync_m10_settings_data(&self, store: Store<WorkbenchStore>) {
        let payload = {
            let guard = self.harness_read();
            collect_m10_settings_payload(&guard)
        };
        apply_m10_settings_payload(store, payload);
        self.sync_active_project_memory_ids(store);
        self.sync_automation_extra_maps(store);
    }

    pub(crate) fn sync_active_project_memory_ids(&self, store: Store<WorkbenchStore>) {
        let active_project = store.shell().active_project_id().get_untracked();
        let ids: Vec<String> = if active_project.trim().is_empty() {
            Vec::new()
        } else {
            self.harness_read()
                .list_memories_for_project(active_project.trim())
                .map(|list| list.into_iter().map(|m| m.id).collect())
                .unwrap_or_default()
        };
        if store.settings().active_project_memory_ids().get_untracked() != ids {
            store.settings().active_project_memory_ids().set(ids);
        }
    }

    pub(in crate::app) fn sync_automation_extra_maps(&self, store: Store<WorkbenchStore>) {
        let guard = self.harness_read();
        let schedules: BTreeMap<String, String> = guard
            .list_automations()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|spec| {
                spec.cron_expr
                    .map(|expr| (spec.id, format!("Cron: {expr}")))
            })
            .collect();
        let run_conversations: BTreeMap<String, String> = guard
            .list_automation_runs(None)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|run| {
                run.conversation_id
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| (run.run_id, t))
            })
            .collect();
        drop(guard);
        let settings = store.settings();
        if settings.automation_schedules().get_untracked() != schedules {
            settings.automation_schedules().set(schedules);
        }
        if settings.automation_run_conversations().get_untracked() != run_conversations {
            settings
                .automation_run_conversations()
                .set(run_conversations);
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
        let settings = store.settings();
        let title = settings.draft_memory_title().get_untracked();
        let content = settings.draft_memory_content().get_untracked();
        if title.trim().is_empty() || content.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请填写记忆标题和内容",
            ))));
        }
        let scope_str = settings.draft_memory_scope().get_untracked();
        let tags: Vec<String> = settings
            .draft_memory_tags()
            .get_untracked()
            .split([',', '，'])
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
        let scope = MemoryScope::parse(&scope_str);
        let editing_id = settings.draft_editing_memory_id().get_untracked();
        let editing_trimmed = editing_id.trim().to_owned();
        let is_editing = !editing_trimmed.is_empty();
        let active_project = store.shell().active_project_id().get_untracked();
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let title_owned = title.trim().to_owned();
            let content_owned = content.trim().to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let existing = if is_editing {
                    guard.get_memory(&editing_trimmed).ok().flatten()
                } else {
                    None
                };
                let project_id = if scope == MemoryScope::Project {
                    let resolved = (!active_project.is_empty())
                        .then_some(active_project)
                        .or_else(|| existing.as_ref().and_then(|rec| rec.project_id.clone()));
                    if resolved.is_none() {
                        let payload = collect_m10_settings_payload(&guard);
                        dispatch_ctx.dispatch(
                            SettingsMsg::M10OperationCompleted {
                                payload: Box::new(payload),
                                toast: None,
                                clear_memory_draft: false,
                                clear_automation_draft: false,
                                refresh_scheduler: false,
                                error: Some(String::from("当前未打开项目，无法保存项目级记忆")),
                            }
                            .into(),
                        );
                        return;
                    }
                    resolved
                } else if scope == MemoryScope::Conversation {
                    (!active_project.is_empty())
                        .then_some(active_project)
                        .or_else(|| existing.as_ref().and_then(|rec| rec.project_id.clone()))
                } else {
                    None
                };
                let conversation_id = if scope == MemoryScope::Conversation {
                    let resolved = (!active_conversation.is_empty())
                        .then_some(active_conversation)
                        .or_else(|| {
                            existing
                                .as_ref()
                                .and_then(|rec| rec.conversation_id.clone())
                        });
                    if resolved.is_none() {
                        let payload = collect_m10_settings_payload(&guard);
                        dispatch_ctx.dispatch(
                            SettingsMsg::M10OperationCompleted {
                                payload: Box::new(payload),
                                toast: None,
                                clear_memory_draft: false,
                                clear_automation_draft: false,
                                refresh_scheduler: false,
                                error: Some(String::from("当前未打开任务，无法保存任务级记忆")),
                            }
                            .into(),
                        );
                        return;
                    }
                    resolved
                } else {
                    existing
                        .as_ref()
                        .and_then(|rec| rec.conversation_id.clone())
                };
                let preserved_source = existing
                    .as_ref()
                    .map(|rec| rec.source)
                    .unwrap_or(MemorySource::Manual);
                let outcome = guard.save_memory(SaveMemoryInput {
                    id: is_editing.then_some(editing_trimmed),
                    scope,
                    project_id,
                    conversation_id,
                    title: title_owned,
                    content: content_owned,
                    tags,
                    source: preserved_source,
                });
                let payload = collect_m10_settings_payload(&guard);
                drop(guard);
                let msg = match outcome {
                    Ok(saved) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: Some((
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
                        )),
                        clear_memory_draft: true,
                        clear_automation_draft: false,
                        refresh_scheduler: false,
                        error: None,
                    },
                    Err(err) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: None,
                        clear_memory_draft: false,
                        clear_automation_draft: false,
                        refresh_scheduler: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let existing = if is_editing {
            self.harness_read()
                .get_memory(&editing_trimmed)
                .ok()
                .flatten()
        } else {
            None
        };
        let project_id = if scope == MemoryScope::Project {
            let resolved = (!active_project.is_empty())
                .then_some(active_project)
                .or_else(|| existing.as_ref().and_then(|rec| rec.project_id.clone()));
            if resolved.is_none() {
                return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                    "当前未打开项目，无法保存项目级记忆",
                ))));
            }
            resolved
        } else if scope == MemoryScope::Conversation {
            (!active_project.is_empty())
                .then_some(active_project)
                .or_else(|| existing.as_ref().and_then(|rec| rec.project_id.clone()))
        } else {
            None
        };
        let preserved_conversation_id = if scope == MemoryScope::Conversation {
            let resolved = (!active_conversation.is_empty())
                .then_some(active_conversation)
                .or_else(|| {
                    existing
                        .as_ref()
                        .and_then(|rec| rec.conversation_id.clone())
                });
            if resolved.is_none() {
                return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                    "当前未打开任务，无法保存任务级记忆",
                ))));
            }
            resolved
        } else {
            existing
                .as_ref()
                .and_then(|rec| rec.conversation_id.clone())
        };
        let preserved_source = existing
            .as_ref()
            .map(|rec| rec.source)
            .unwrap_or(MemorySource::Manual);

        let saved = self.harness_read().save_memory(SaveMemoryInput {
            id: is_editing.then_some(editing_trimmed),
            scope,
            project_id,
            conversation_id: preserved_conversation_id,
            title: title.trim().to_owned(),
            content: content.trim().to_owned(),
            tags,
            source: preserved_source,
        })?;
        Self::clear_memory_draft(store);
        self.sync_m10_settings_data(store);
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

    pub(super) fn clear_memory_draft(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings.draft_editing_memory_id().set(String::new());
        settings.draft_memory_scope().set(String::from("global"));
        settings.draft_memory_title().set(String::new());
        settings.draft_memory_content().set(String::new());
        settings.draft_memory_tags().set(String::new());
        settings.active_editor().set(SettingsEditor::None);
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
        let settings = session.store.settings();
        if let Some(row) = settings
            .memories()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == id)
        {
            settings.draft_editing_memory_id().set(row.id);
            settings.draft_memory_scope().set(row.scope);
            settings.draft_memory_title().set(row.title);
            settings.draft_memory_content().set(row.content);
            settings.draft_memory_tags().set(row.tags_text);
            settings.active_editor().set(SettingsEditor::Memory);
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
        Self::clear_memory_draft(session.store);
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
        let clear_draft = store.settings().draft_editing_memory_id().get_untracked() == id;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let id_owned = id.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = guard.delete_memory(&id_owned);
                let payload = collect_m10_settings_payload(&guard);
                drop(guard);
                let msg = match outcome {
                    Ok(_) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: Some(("info", String::from("已删除记忆"))),
                        clear_memory_draft: clear_draft,
                        clear_automation_draft: false,
                        refresh_scheduler: false,
                        error: None,
                    },
                    Err(err) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: None,
                        clear_memory_draft: false,
                        clear_automation_draft: false,
                        refresh_scheduler: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        self.harness_read().delete_memory(id)?;
        if clear_draft {
            Self::clear_memory_draft(store);
        }
        self.sync_m10_settings_data(store);
        self.show_toast(store, "info", "已删除记忆");
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn clear_automation_draft(store: Store<WorkbenchStore>) {
        let settings = store.settings();
        settings.draft_editing_automation_id().set(String::new());
        settings.draft_automation_name().set(String::new());
        settings.draft_automation_prompt().set(String::new());
        settings
            .draft_automation_schedule_kind()
            .set(String::from("interval"));
        settings
            .draft_automation_interval_secs()
            .set(String::from("3600"));
        settings.draft_automation_cron_expr().set(String::new());
        settings.draft_automation_timezone().set(String::new());
        settings
            .draft_automation_permission_mode()
            .set(String::from("ask"));
        settings.draft_automation_project_id().set(String::new());
        settings.draft_automation_cost_limit().set(String::new());
        settings.active_editor().set(SettingsEditor::None);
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
        let settings = store.settings();
        let name = settings.draft_automation_name().get_untracked();
        let prompt = settings.draft_automation_prompt().get_untracked();
        if name.trim().is_empty() || prompt.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请填写定时任务名称和执行指令",
            ))));
        }
        let is_cron = settings.draft_automation_schedule_kind().get_untracked() == "cron";
        let cron_raw = settings.draft_automation_cron_expr().get_untracked();
        let timezone_raw = settings.draft_automation_timezone().get_untracked();
        let timezone_opt = if is_cron {
            let trimmed = timezone_raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        } else {
            None
        };
        let cron_expr = if is_cron {
            let trimmed = cron_raw.trim();
            if trimmed.split_whitespace().count() != 5 {
                return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                    "请输入合法的 5 段 Cron 表达式（如 0 9 * * 1-5）",
                ))));
            }
            Some(trimmed.to_owned())
        } else {
            None
        };
        let interval_raw = settings.draft_automation_interval_secs().get_untracked();
        let interval_secs = if is_cron {
            interval_raw
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|v| *v >= 60)
                .unwrap_or(3600)
        } else {
            let secs = interval_raw.trim().parse::<u64>().map_err(|_| {
                DesktopError::Harness(HarnessError::Agent(String::from(
                    "执行间隔必须为不少于 60 秒的整数",
                )))
            })?;
            if secs < 60 {
                return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                    "执行间隔不能少于 60 秒",
                ))));
            }
            secs
        };
        let permission_mode = Some(parse_automation_permission_mode(
            &settings.draft_automation_permission_mode().get_untracked(),
        ));
        let cost_limit_cents = crate::store::parse_cost_limit_cents(
            &settings.draft_automation_cost_limit().get_untracked(),
        )
        .map_err(|_| {
            DesktopError::Harness(HarnessError::Agent(String::from(
                "费用上限必须是大于 0 的美元金额",
            )))
        })?;
        let draft_project = settings.draft_automation_project_id().get_untracked();
        let explicit_project_id =
            (!draft_project.trim().is_empty()).then(|| draft_project.trim().to_owned());
        let pid = store.shell().active_project_id().get_untracked();
        let editing_id = settings.draft_editing_automation_id().get_untracked();
        let editing_trimmed = editing_id.trim().to_owned();
        let is_editing = !editing_trimmed.is_empty();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let name_owned = name.trim().to_owned();
            let prompt_owned = prompt.trim().to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let existing = if is_editing {
                    guard.get_automation(&editing_trimmed).ok().flatten()
                } else {
                    None
                };
                let preserved_enabled = existing.as_ref().map(|a| a.enabled).unwrap_or(true);
                let preserved_conversation_id =
                    existing.as_ref().and_then(|a| a.conversation_id.clone());
                let preserved_project_id = explicit_project_id
                    .or_else(|| existing.as_ref().and_then(|a| a.project_id.clone()))
                    .or_else(|| (!pid.is_empty()).then_some(pid));
                let outcome = guard.automation_service().save_automation_with_timezone(
                    SaveAutomationInput {
                        id: is_editing.then_some(editing_trimmed),
                        name: name_owned,
                        prompt: prompt_owned,
                        interval_secs,
                        cron_expr,
                        permission_mode,
                        cost_limit_cents,
                        project_id: preserved_project_id,
                        conversation_id: preserved_conversation_id,
                        enabled: preserved_enabled,
                    },
                    timezone_opt.as_deref(),
                );
                let payload = collect_m10_settings_payload(&guard);
                drop(guard);
                let msg = match outcome {
                    Ok(saved) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: Some((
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
                        )),
                        clear_memory_draft: false,
                        clear_automation_draft: true,
                        refresh_scheduler: true,
                        error: None,
                    },
                    Err(err) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: None,
                        clear_memory_draft: false,
                        clear_automation_draft: false,
                        refresh_scheduler: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let existing = if is_editing {
            self.harness_read()
                .get_automation(&editing_trimmed)
                .ok()
                .flatten()
        } else {
            None
        };
        let preserved_enabled = existing.as_ref().map(|a| a.enabled).unwrap_or(true);
        let preserved_conversation_id = existing.as_ref().and_then(|a| a.conversation_id.clone());
        let preserved_project_id = explicit_project_id
            .or_else(|| existing.as_ref().and_then(|a| a.project_id.clone()))
            .or_else(|| (!pid.is_empty()).then_some(pid));

        let saved = self
            .harness_read()
            .automation_service()
            .save_automation_with_timezone(
                SaveAutomationInput {
                    id: is_editing.then_some(editing_trimmed),
                    name: name.trim().to_owned(),
                    prompt: prompt.trim().to_owned(),
                    interval_secs,
                    cron_expr,
                    permission_mode,
                    cost_limit_cents,
                    project_id: preserved_project_id,
                    conversation_id: preserved_conversation_id,
                    enabled: preserved_enabled,
                },
                timezone_opt.as_deref(),
            )?;
        Self::clear_automation_draft(store);
        self.sync_m10_settings_data(store);
        self.refresh_automation_scheduler();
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
        let settings = session.store.settings();
        if let Ok(Some(spec)) = self.harness_read().get_automation(id) {
            settings.draft_editing_automation_id().set(spec.id);
            settings.draft_automation_name().set(spec.name);
            settings.draft_automation_prompt().set(spec.prompt);
            settings
                .draft_automation_interval_secs()
                .set(spec.interval_secs.max(60).to_string());
            if let Some(cron) = spec.cron_expr {
                settings
                    .draft_automation_schedule_kind()
                    .set(String::from("cron"));
                settings.draft_automation_cron_expr().set(cron);
            } else {
                settings
                    .draft_automation_schedule_kind()
                    .set(String::from("interval"));
                settings.draft_automation_cron_expr().set(String::new());
            }
            settings
                .draft_automation_timezone()
                .set(spec.timezone.unwrap_or_default());
            settings.draft_automation_permission_mode().set(
                spec.permission_mode
                    .map(format_automation_permission_mode)
                    .unwrap_or_else(|| String::from("ask")),
            );
            settings
                .draft_automation_project_id()
                .set(spec.project_id.unwrap_or_default());
            settings.draft_automation_cost_limit().set(
                spec.cost_limit_cents
                    .map(|cents| format!("{:.2}", cents as f64 / 100.0))
                    .unwrap_or_default(),
            );
            settings.active_editor().set(SettingsEditor::Automation);
            cx.flush_reactive()?;
            return Ok(());
        }
        if let Some(row) = settings
            .automations()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == id)
        {
            settings.draft_editing_automation_id().set(row.id);
            settings.draft_automation_name().set(row.name);
            settings.draft_automation_prompt().set(row.prompt);
            settings
                .draft_automation_interval_secs()
                .set(row.interval_secs.to_string());
            settings
                .draft_automation_schedule_kind()
                .set(String::from("interval"));
            settings.draft_automation_cron_expr().set(String::new());
            settings.draft_automation_timezone().set(row.timezone);
            settings
                .draft_automation_permission_mode()
                .set(String::from("ask"));
            settings.draft_automation_project_id().set(String::new());
            settings.draft_automation_cost_limit().set(String::new());
            settings.active_editor().set(SettingsEditor::Automation);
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
        Self::clear_automation_draft(session.store);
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let id_owned = id.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = guard.toggle_automation(&id_owned, enabled);
                let payload = collect_m10_settings_payload(&guard);
                drop(guard);
                let msg = match outcome {
                    Ok(_) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: Some((
                            "info",
                            if enabled {
                                String::from("已启用定时任务")
                            } else {
                                String::from("已暂停定时任务")
                            },
                        )),
                        clear_memory_draft: false,
                        clear_automation_draft: false,
                        refresh_scheduler: true,
                        error: None,
                    },
                    Err(err) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: None,
                        clear_memory_draft: false,
                        clear_automation_draft: false,
                        refresh_scheduler: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        self.harness_read().toggle_automation(id, enabled)?;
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
        let auto_name = self
            .harness_read()
            .get_automation(id)
            .ok()
            .flatten()
            .map(|a| a.name)
            .unwrap_or_else(|| id.to_owned());
        if let Some(ctx) = context {
            store.settings().running_automation_id().set(id.to_owned());
            let turn_executor = self.harness_read().turn_executor();
            let dispatch_ctx = ctx.clone();
            let target_id = id.to_owned();
            let conversation_name = auto_name.clone();
            std::thread::spawn(move || {
                let result = turn_executor
                    .run_automation_now(&target_id)
                    .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(
                    SettingsMsg::ManualAutomationRunCompleted {
                        id: target_id,
                        name: conversation_name,
                        result,
                    }
                    .into(),
                );
            });
            self.show_toast(store, "info", format!("正在手动运行「{auto_name}」..."));
            cx.flush_reactive()?;
            return Ok(());
        }
        let record = self.harness_read().run_automation_now(id)?;
        self.sync_m10_settings_data(store);
        let (kind, msg) = if let Some(err) = record.error {
            ("warning", format!("任务「{auto_name}」运行失败：{err}"))
        } else {
            (
                "success",
                format!("任务「{auto_name}」已执行：{}", record.summary),
            )
        };
        self.show_toast(store, kind, msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn handle_manual_automation_run_completed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        id: &str,
        name: &str,
        result: Result<AutomationRunRecord, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        if settings.running_automation_id().get_untracked() == id {
            settings.running_automation_id().set(String::new());
        }
        self.sync_m10_settings_data(store);
        match result {
            Ok(record) => {
                if let Some(err) = record.error {
                    self.show_toast(store, "warning", format!("任务「{name}」运行失败：{err}"));
                } else {
                    self.show_toast(
                        store,
                        "success",
                        format!("任务「{name}」已执行：{}", record.summary),
                    );
                }
            }
            Err(err) => {
                self.show_toast(store, "warning", format!("任务「{name}」运行失败：{err}"));
            }
        }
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
        let clear_draft = store
            .settings()
            .draft_editing_automation_id()
            .get_untracked()
            == id;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let id_owned = id.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let outcome = guard.delete_automation(&id_owned);
                let payload = collect_m10_settings_payload(&guard);
                drop(guard);
                let msg = match outcome {
                    Ok(_) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: Some(("info", String::from("已删除定时任务"))),
                        clear_memory_draft: false,
                        clear_automation_draft: clear_draft,
                        refresh_scheduler: true,
                        error: None,
                    },
                    Err(err) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: None,
                        clear_memory_draft: false,
                        clear_automation_draft: false,
                        refresh_scheduler: false,
                        error: Some(err.to_string()),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        self.harness_read().delete_automation(id)?;
        if clear_draft {
            Self::clear_automation_draft(store);
        }
        self.sync_m10_settings_data(store);
        self.refresh_automation_scheduler();
        self.show_toast(store, "info", "已删除定时任务");
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn refresh_automation_scheduler(&mut self) {
        let next_tick = self
            .harness_read()
            .list_automations()
            .ok()
            .and_then(|list| compute_next_automation_wakeup_from_specs(&list));
        self.timers.automation_tick_at = next_tick;
    }

    pub fn trigger_periodic_automation_tick(
        &mut self,
        _now: Instant,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> bool {
        let automations = self.harness_read().list_automations().unwrap_or_default();
        self.timers.automation_tick_at = compute_next_automation_wakeup_from_specs(&automations);
        let enabled: Vec<&AutomationSpec> = automations.iter().filter(|a| a.enabled).collect();
        if enabled.is_empty() {
            return false;
        }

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
        if self
            .timers
            .automation_tick_in_flight
            .swap(true, Ordering::AcqRel)
        {
            return false;
        }

        let turn_executor = self.harness_read().turn_executor();
        let in_flight = Arc::clone(&self.timers.automation_tick_in_flight);
        let dispatch_ctx = context.cloned();

        std::thread::spawn(move || {
            let outcome = turn_executor.tick_due_automations();
            in_flight.store(false, Ordering::Release);
            if let Some(ctx) = dispatch_ctx {
                match outcome {
                    Ok(runs) => {
                        ctx.dispatch(
                            SettingsMsg::AutomationTickCompleted { runs, error: None }.into(),
                        );
                    }
                    Err(err) => {
                        ctx.dispatch(
                            SettingsMsg::AutomationTickCompleted {
                                runs: Vec::new(),
                                error: Some(err.to_string()),
                            }
                            .into(),
                        );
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
        if let Some(err) = error {
            self.show_toast(store, "warning", format!("定时任务自动检查失败：{err}"));
        } else if !runs.is_empty() {
            let (title, body) = automation_tick_notification_content(&runs);
            let has_attention = runs.iter().any(|r| {
                r.is_waiting_approval()
                    || matches!(r.run_status, AutomationRunStatus::Failed)
                    || matches!(r.status, ProductWorkflowRunStatus::Failed)
            });
            let toast_tone = if has_attention { "warning" } else { "info" };
            let toast_msg = if runs.len() == 1 {
                format!("{title}：{body}")
            } else {
                title.clone()
            };
            self.show_toast(store, toast_tone, &toast_msg);
            if !self.is_in_front() {
                let _ = lilia_platform::send_desktop_notification(&title, &body);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_automation_run_conversation_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let trimmed = conversation_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let parsed_conversation = ConversationId::new(trimmed).map_err(HarnessError::from)?;
        let project_id = {
            let guard = self.harness_read();
            guard
                .list_conversations()?
                .into_iter()
                .find(|t| t.id == parsed_conversation)
                .map(|t| t.project_id.as_str().to_owned())
        };
        if let Some(pid) = project_id
            && let Some(session) = self.windows.get(&window_id)
            && session.store.shell().active_project_id().get_untracked() != pid
        {
            self.show_workspace(session.store, &pid, "");
        }
        self.select_conversation(window_id, cx, trimmed)?;
        self.select_tab(window_id, cx, crate::store::WorkbenchTab::Conversation)?;
        Ok(())
    }
}

fn parse_automation_permission_mode(raw: &str) -> LiliaPermissionMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "full" | "auto_edit" | "autoedit" => LiliaPermissionMode::AutoEdit,
        "bypass" => LiliaPermissionMode::Bypass,
        "read_only" | "readonly" => LiliaPermissionMode::ReadOnly,
        _ => LiliaPermissionMode::Ask,
    }
}

fn format_automation_permission_mode(mode: LiliaPermissionMode) -> String {
    match mode {
        LiliaPermissionMode::Ask => String::from("ask"),
        LiliaPermissionMode::AutoEdit => String::from("full"),
        LiliaPermissionMode::Bypass => String::from("bypass"),
        LiliaPermissionMode::ReadOnly => String::from("read_only"),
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

pub(in crate::app) fn memory_row_from_record(rec: &MemoryRecord) -> MemoryItemRow {
    MemoryItemRow {
        id: rec.id.clone(),
        scope: rec.scope.as_str().to_owned(),
        title: rec.title.clone(),
        content: rec.content.clone(),
        tags_text: rec.tags.join(", "),
        source: rec.source.as_str().to_owned(),
    }
}

pub(in crate::app) fn automation_row_from_spec(spec: &AutomationSpec) -> AutomationItemRow {
    let last_run_label = spec
        .last_run_at_ms
        .map(format_relative_ms)
        .unwrap_or_default();
    AutomationItemRow {
        id: spec.id.clone(),
        name: spec.name.clone(),
        prompt: spec.prompt.clone(),
        interval_secs: spec.interval_secs,
        timezone: spec.timezone.clone().unwrap_or_default(),
        enabled: spec.enabled,
        last_run_label,
    }
}

fn format_run_timestamp_label(started_at_ms: u64, finished_at_ms: Option<u64>) -> String {
    let rel = format_relative_ms(started_at_ms);
    if let Some(finished) = finished_at_ms
        && finished >= started_at_ms
    {
        let dur_ms = finished - started_at_ms;
        let dur_text = if dur_ms < 1_000 {
            format!("{dur_ms} ms")
        } else if dur_ms < 60_000 {
            format!("{:.1} 秒", dur_ms as f64 / 1_000.0)
        } else {
            let secs = dur_ms / 1_000;
            format!("{} 分 {} 秒", secs / 60, secs % 60)
        };
        format!("{rel} · 耗时 {dur_text}")
    } else {
        rel
    }
}

pub(crate) fn automation_tick_notification_content(
    runs: &[AutomationRunRecord],
) -> (String, String) {
    let failed: Vec<&AutomationRunRecord> = runs
        .iter()
        .filter(|r| {
            !r.is_waiting_approval()
                && (matches!(r.run_status, AutomationRunStatus::Failed)
                    || matches!(r.status, ProductWorkflowRunStatus::Failed))
        })
        .collect();
    let waiting: Vec<&AutomationRunRecord> =
        runs.iter().filter(|r| r.is_waiting_approval()).collect();

    if !failed.is_empty() && !waiting.is_empty() {
        let detail = failed[0]
            .error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let s = failed[0].summary.trim();
                (!s.is_empty()).then_some(s)
            })
            .unwrap_or("请打开设置查看失败与待审批详情");
        return (
            format!(
                "LiliaCode 定时任务需处理（{} 项失败，{} 项等待审批）",
                failed.len(),
                waiting.len()
            ),
            detail.to_owned(),
        );
    }

    if !failed.is_empty() {
        let title = if failed.len() == runs.len() {
            String::from("LiliaCode 定时任务执行失败")
        } else {
            format!(
                "LiliaCode 定时任务部分失败（{} / {} 项）",
                failed.len(),
                runs.len()
            )
        };
        let body = failed[0]
            .error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let s = failed[0].summary.trim();
                (!s.is_empty()).then_some(s)
            })
            .unwrap_or("定时任务执行失败，请查看最近执行记录");
        return (title, body.to_owned());
    }

    if !waiting.is_empty() {
        let title = String::from("LiliaCode 定时任务等待审批");
        let body = waiting[0]
            .error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let s = waiting[0].summary.trim();
                (!s.is_empty()).then_some(s)
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("有 {} 项定时任务正在等待您的审批", waiting.len()));
        return (title, body);
    }

    let title = String::from("LiliaCode 定时任务已完成");
    let body = runs
        .first()
        .map(|r| r.summary.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("定时任务已自动执行 {} 项", runs.len()));
    (title, body)
}

pub(crate) fn automation_run_row_from_record(run: &AutomationRunRecord) -> AutomationRunRow {
    let error = run.error.clone().unwrap_or_default();
    let status = if run.is_waiting_approval() {
        String::from("等待审批")
    } else {
        match run.status {
            lilia_harness::ProductWorkflowRunStatus::Running => String::from("运行中"),
            lilia_harness::ProductWorkflowRunStatus::Completed => String::from("已完成"),
            lilia_harness::ProductWorkflowRunStatus::Failed => String::from("失败"),
            lilia_harness::ProductWorkflowRunStatus::Cancelled => String::from("已取消"),
            lilia_harness::ProductWorkflowRunStatus::Queued => String::from("排队中"),
            lilia_harness::ProductWorkflowRunStatus::Interrupted => String::from("已中断"),
            lilia_harness::ProductWorkflowRunStatus::Waiting => String::from("等待审批"),
        }
    };
    AutomationRunRow {
        run_id: run.run_id.clone(),
        automation_id: run.automation_id.clone(),
        status,
        started_at_label: format_run_timestamp_label(run.started_at_ms, run.finished_at_ms),
        summary: run.summary.clone(),
        error,
    }
}

pub(in crate::app) fn collect_m10_settings_payload(
    harness: &LiliaHarnessRuntime,
) -> M10SettingsPayload {
    let memories = harness
        .list_memories(None, None)
        .map(|list| list.iter().map(memory_row_from_record).collect())
        .unwrap_or_default();
    let automations = harness
        .list_automations()
        .map(|list| list.iter().map(automation_row_from_spec).collect())
        .unwrap_or_default();
    let automation_runs = harness
        .list_automation_runs(None)
        .map(|list| list.iter().map(automation_run_row_from_record).collect())
        .unwrap_or_default();
    let migration_runs = harness
        .list_migration_runs()
        .map(|list| list.iter().map(migration_run_row_from_record).collect())
        .unwrap_or_default();
    let active_profile_id = harness.active_profile_spec().profile_id.clone();
    let custom_profiles: Vec<CustomProfileRow> = harness
        .list_custom_profiles()
        .map(|list| {
            list.iter()
                .map(|p| custom_profile_row_from_named(p, &active_profile_id))
                .collect()
        })
        .unwrap_or_default();
    M10SettingsPayload {
        memories,
        automations,
        automation_runs,
        migration_runs,
        custom_profiles,
    }
}

pub(in crate::app) fn apply_m10_settings_payload(
    store: Store<WorkbenchStore>,
    payload: M10SettingsPayload,
) {
    let settings = store.settings();
    if settings.memories().get_untracked() != payload.memories {
        settings.memories().set(payload.memories);
    }
    if settings.automations().get_untracked() != payload.automations {
        settings.automations().set(payload.automations);
    }
    if settings.automation_runs().get_untracked() != payload.automation_runs {
        settings.automation_runs().set(payload.automation_runs);
    }
    if settings.migration_runs().get_untracked() != payload.migration_runs {
        settings.migration_runs().set(payload.migration_runs);
    }
    let conv = store.conversation();
    if conv.composer().custom_profiles().get_untracked() != payload.custom_profiles {
        conv.composer()
            .custom_profiles()
            .set(payload.custom_profiles);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_status_badges_and_tick_notifications_distinguish_waiting_and_failed() {
        let waiting = AutomationRunRecord {
            run_id: String::from("r1"),
            automation_id: String::from("a1"),
            conversation_id: None,
            status: ProductWorkflowRunStatus::Failed,
            run_status: AutomationRunStatus::WaitingApproval,
            started_at_ms: 100,
            finished_at_ms: None,
            summary: String::from("Need tool permission"),
            error: None,
        };
        let failed = AutomationRunRecord {
            run_id: String::from("r2"),
            automation_id: String::from("a2"),
            conversation_id: None,
            status: ProductWorkflowRunStatus::Failed,
            run_status: AutomationRunStatus::Failed,
            started_at_ms: 200,
            finished_at_ms: Some(300),
            summary: String::new(),
            error: Some(String::from("timeout")),
        };
        let completed = AutomationRunRecord {
            run_id: String::from("r3"),
            automation_id: String::from("a3"),
            conversation_id: None,
            status: ProductWorkflowRunStatus::Completed,
            run_status: AutomationRunStatus::Completed,
            started_at_ms: 300,
            finished_at_ms: Some(400),
            summary: String::from("Synced repository"),
            error: None,
        };

        assert_eq!(automation_run_row_from_record(&waiting).status, "等待审批");
        assert_eq!(automation_run_row_from_record(&failed).status, "失败");
        assert_eq!(automation_run_row_from_record(&completed).status, "已完成");

        let (w_title, w_body) =
            automation_tick_notification_content(std::slice::from_ref(&waiting));
        assert!(w_title.contains("等待审批"));
        assert!(w_body.contains("Need tool permission"));

        let (f_title, f_body) = automation_tick_notification_content(std::slice::from_ref(&failed));
        assert!(f_title.contains("失败"));
        assert!(f_body.contains("timeout"));

        let (m_title, _) = automation_tick_notification_content(&[failed, waiting]);
        assert!(m_title.contains("1 项失败") && m_title.contains("1 项等待审批"));

        let (c_title, c_body) = automation_tick_notification_content(&[completed]);
        assert!(c_title.contains("已完成"));
        assert!(c_body.contains("Synced repository"));
    }
}
