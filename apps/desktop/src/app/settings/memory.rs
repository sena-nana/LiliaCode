use lilia_harness::{
    HarnessError, LiliaHarnessRuntime, MemoryRecord, MemoryScope, MemorySource, SaveMemoryInput,
};
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::{M10SettingsPayload, SettingsMsg};
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, CustomProfileRow, MemoryItemRow,
    SettingsEditor, SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields,
};

use super::migration_run_row_from_record;
use super::providers::custom_profile_rows;

impl LiliaDesktopApp {
    pub(in crate::app) fn sync_m10_settings_data(&self, store: Store<WorkbenchStore>) {
        let payload = {
            let guard = self.harness_read();
            collect_m10_settings_payload(&guard)
        };
        apply_m10_settings_payload(store, payload);
        self.sync_active_project_memory_ids(store);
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
                        error: None,
                    },
                    Err(err) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: None,
                        clear_memory_draft: false,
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
                        error: None,
                    },
                    Err(err) => SettingsMsg::M10OperationCompleted {
                        payload: Box::new(payload),
                        toast: None,
                        clear_memory_draft: false,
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

pub(in crate::app) fn collect_m10_settings_payload(
    harness: &LiliaHarnessRuntime,
) -> M10SettingsPayload {
    let memories = harness
        .list_memories(None, None)
        .map(|list| list.iter().map(memory_row_from_record).collect())
        .unwrap_or_default();
    let migration_runs = harness
        .list_migration_runs()
        .map(|list| list.iter().map(migration_run_row_from_record).collect())
        .unwrap_or_default();
    let active_profile_id = harness.active_profile_spec().profile_id.clone();
    let custom_profiles: Vec<CustomProfileRow> = harness
        .list_custom_profiles()
        .map(|list| custom_profile_rows(&list, &active_profile_id))
        .unwrap_or_default();
    M10SettingsPayload {
        memories,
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
