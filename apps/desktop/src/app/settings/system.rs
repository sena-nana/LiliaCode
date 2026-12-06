use lilia_harness::{HarnessError, MigrationRunRecord, RemoteBridgeServer, RemoteControlStatus};
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::app::{DesktopError, LiliaDesktopApp};
use crate::messages::SettingsMsg;
use crate::store::{
    MigrationRunRow, RemoteDeviceRow, SettingsStoreStoreFields, ShellStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, remote_device_rows_from_status,
};

impl LiliaDesktopApp {
    pub fn remote_toggle_host(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let remote_bridge = std::sync::Arc::clone(&self.remote_bridge);
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = (|| -> Result<(RemoteControlStatus, bool), String> {
                    let current = guard.remote_status().map_err(|e| e.to_string())?;
                    let next_enabled = !current.host_enabled;
                    let mut bridge_guard = remote_bridge.lock().unwrap_or_else(|e| e.into_inner());
                    if next_enabled && bridge_guard.is_none() {
                        *bridge_guard =
                            Some(guard.start_lan_remote_bridge().map_err(|e| e.to_string())?);
                    }
                    let status = guard
                        .remote_set_host_enabled(next_enabled)
                        .map_err(|e| e.to_string())?;
                    if !next_enabled {
                        bridge_guard.take();
                    }
                    Ok((status, next_enabled))
                })();
                let fallback_status = guard.remote_status().ok();
                drop(guard);
                let msg = match res {
                    Ok((status, next_enabled)) => SettingsMsg::RemoteSynced {
                        status: Some(status),
                        keep_awake_changed: None,
                        host_enabled_changed: Some(next_enabled),
                        toast: Some((
                            "info",
                            String::from(if next_enabled {
                                "已启用远程控制"
                            } else {
                                "已停用远程控制"
                            }),
                        )),
                        error: None,
                    },
                    Err(err) => SettingsMsg::RemoteSynced {
                        status: fallback_status,
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: None,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let current = self.harness_read().remote_status()?;
        let next_enabled = !current.host_enabled;
        if next_enabled {
            let mut bridge_guard = self.remote_bridge.lock().unwrap_or_else(|e| e.into_inner());
            if bridge_guard.is_none() {
                let bridge = self.harness_read().start_lan_remote_bridge()?;
                *bridge_guard = Some(bridge);
            }
        }
        let status = self.harness_read().remote_set_host_enabled(next_enabled)?;
        if !next_enabled && let Ok(mut bridge_guard) = self.remote_bridge.lock() {
            bridge_guard.take();
        }
        self.sync_tray_remote_host_enabled(next_enabled);
        Self::apply_remote_status(store, &status);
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

    pub fn remote_toggle_keep_awake(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = (|| -> Result<(RemoteControlStatus, bool), String> {
                    let current = guard
                        .remote_status()
                        .map_err(|e| e.to_string())?
                        .keep_awake_enabled;
                    let next = !current;
                    let status = guard
                        .remote_set_keep_awake_enabled(next)
                        .map_err(|e| e.to_string())?;
                    Ok((status, next))
                })();
                let fallback = guard.remote_status().ok();
                drop(guard);
                let msg = match res {
                    Ok((status, next)) => SettingsMsg::RemoteSynced {
                        status: Some(status),
                        keep_awake_changed: Some(next),
                        host_enabled_changed: None,
                        toast: Some((
                            "info",
                            String::from(if next {
                                "已开启系统防休眠"
                            } else {
                                "已关闭系统防休眠"
                            }),
                        )),
                        error: None,
                    },
                    Err(err) => SettingsMsg::RemoteSynced {
                        status: fallback,
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: None,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let current = self.harness_read().remote_status()?.keep_awake_enabled;
        let next = !current;
        let status = self.harness_read().remote_set_keep_awake_enabled(next)?;
        self.set_keep_awake_active(next);
        self.sync_tray_keep_awake_checked(next);
        Self::apply_remote_status(store, &status);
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let remote_bridge = std::sync::Arc::clone(&self.remote_bridge);
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = (|| -> Result<RemoteControlStatus, String> {
                    let current = guard.remote_status().map_err(|e| e.to_string())?;
                    let mut bridge_guard = remote_bridge.lock().unwrap_or_else(|e| e.into_inner());
                    if current.host_enabled && bridge_guard.is_none() {
                        *bridge_guard =
                            Some(guard.start_lan_remote_bridge().map_err(|e| e.to_string())?);
                    }
                    let bridge_url = bridge_guard
                        .as_ref()
                        .map(RemoteBridgeServer::bridge_url)
                        .unwrap_or_else(|| String::from("http://127.0.0.1:41478"));
                    guard
                        .remote_start_pairing(&bridge_url)
                        .map_err(|e| e.to_string())?;
                    guard.remote_status().map_err(|e| e.to_string())
                })();
                let fallback = guard.remote_status().ok();
                drop(guard);
                let msg = match res {
                    Ok(status) => SettingsMsg::RemoteSynced {
                        status: Some(status),
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: Some(("info", String::from("已开启远程配对"))),
                        error: None,
                    },
                    Err(err) => SettingsMsg::RemoteSynced {
                        status: fallback,
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: None,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let current = self.harness_read().remote_status()?;
        let mut bridge_guard = self.remote_bridge.lock().unwrap_or_else(|e| e.into_inner());
        if current.host_enabled && bridge_guard.is_none() {
            let bridge = self.harness_read().start_lan_remote_bridge()?;
            *bridge_guard = Some(bridge);
        }
        let bridge_url = bridge_guard
            .as_ref()
            .map(RemoteBridgeServer::bridge_url)
            .unwrap_or_else(|| String::from("http://127.0.0.1:41478"));
        drop(bridge_guard);
        self.harness_read().remote_start_pairing(&bridge_url)?;
        self.sync_remote(store)?;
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard.remote_cancel_pairing().map_err(|e| e.to_string());
                let fallback = guard.remote_status().ok();
                drop(guard);
                let msg = match res {
                    Ok(status) => SettingsMsg::RemoteSynced {
                        status: Some(status),
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: Some(("info", String::from("已取消远程配对"))),
                        error: None,
                    },
                    Err(err) => SettingsMsg::RemoteSynced {
                        status: fallback,
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: None,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let status = self.harness_read().remote_cancel_pairing()?;
        Self::apply_remote_status(store, &status);
        self.show_toast(store, "info", "已取消远程配对");
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn copy_remote_pairing_uri(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let uri = store.shell().remote_pairing_uri().get_untracked();
        if uri.trim().is_empty() {
            return Ok(());
        }
        match crate::clipboard::write_text(&uri) {
            Ok(()) => self.show_toast(store, "success", "已复制配对链接到剪贴板"),
            Err(_) => self.show_toast(store, "error", "复制配对链接失败，请手动复制"),
        }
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let device_owned = device_id.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .remote_revoke_device(&device_owned)
                    .map_err(|e| e.to_string());
                let fallback = guard.remote_status().ok();
                drop(guard);
                let msg = match res {
                    Ok(status) => SettingsMsg::RemoteSynced {
                        status: Some(status),
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: Some(("info", format!("已撤销设备 `{device_owned}`"))),
                        error: None,
                    },
                    Err(err) => SettingsMsg::RemoteSynced {
                        status: fallback,
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: None,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let status = self.harness_read().remote_revoke_device(device_id)?;
        Self::apply_remote_status(store, &status);
        self.show_toast(store, "info", format!("已撤销设备 `{device_id}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn remote_toggle_require_hmac(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let next = !guard.remote_require_hmac();
                let res = guard
                    .remote_set_require_hmac(next)
                    .map_err(|e| e.to_string());
                let actual = guard.remote_require_hmac();
                drop(guard);
                let msg = match res {
                    Ok(()) => SettingsMsg::RemoteRequireHmacSynced {
                        require_hmac: Some(actual),
                        toast: Some((
                            "info",
                            String::from(if actual {
                                "已开启远控 HMAC 防重放签名强制校验"
                            } else {
                                "已关闭远控 HMAC 防重放签名强制校验"
                            }),
                        )),
                        error: None,
                    },
                    Err(err) => SettingsMsg::RemoteRequireHmacSynced {
                        require_hmac: Some(actual),
                        toast: None,
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let next = !self.harness_read().remote_require_hmac();
        self.harness_read().remote_set_require_hmac(next)?;
        let actual = self.harness_read().remote_require_hmac();
        store.settings().remote_require_hmac().set(actual);
        self.show_toast(
            store,
            "info",
            if actual {
                "已开启远控 HMAC 防重放签名强制校验"
            } else {
                "已关闭远控 HMAC 防重放签名强制校验"
            },
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_lilia_home_dir(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let home = self.harness_read().paths().home().to_path_buf();
        let _ = std::fs::create_dir_all(&home);
        match lilia_platform::launcher::open_path(home) {
            Ok(()) => self.show_toast(store, "info", "已打开 LiliaCode 数据目录"),
            Err(err) => self.show_toast(store, "error", format!("打开数据目录失败：{err}")),
        }
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub(in crate::app) fn sync_remote(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let guard = self.harness_read();
        let status = guard.remote_status()?;
        let require_hmac = guard.remote_require_hmac();
        let home_path = guard.paths().home().to_string_lossy().into_owned();
        drop(guard);
        Self::apply_remote_status(store, &status);
        if store.settings().remote_require_hmac().get_untracked() != require_hmac {
            store.settings().remote_require_hmac().set(require_hmac);
        }
        if store.settings().lilia_home_path().get_untracked() != home_path {
            store.settings().lilia_home_path().set(home_path);
        }
        Ok(())
    }

    pub(super) fn apply_remote_status(store: Store<WorkbenchStore>, status: &RemoteControlStatus) {
        let shell = store.shell();
        if shell.remote_host_enabled().get_untracked() != status.host_enabled {
            shell.remote_host_enabled().set(status.host_enabled);
        }
        if shell.remote_keep_awake().get_untracked() != status.keep_awake_enabled {
            shell.remote_keep_awake().set(status.keep_awake_enabled);
        }
        if shell.remote_state_label().get_untracked() != status.state {
            shell.remote_state_label().set(status.state.clone());
        }
        if shell.remote_pc_name().get_untracked() != status.pc_name {
            shell.remote_pc_name().set(status.pc_name.clone());
        }
        let pairing_uri = status
            .active_pairing
            .as_ref()
            .map(|pairing| pairing.pairing_uri.clone())
            .unwrap_or_default();
        if shell.remote_pairing_uri().get_untracked() != pairing_uri {
            shell.remote_pairing_uri().set(pairing_uri);
        }
        let devices: Vec<RemoteDeviceRow> = remote_device_rows_from_status(status);
        if shell.remote_devices().get_untracked() != devices {
            shell.remote_devices().set(devices);
        }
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
        let settings = store.settings();
        settings.legacy_preview_ready().set(false);
        settings.legacy_preview_summary().set(String::new());
        settings.legacy_preview_warnings().set(String::new());
        let path = settings.draft_legacy_db_path().get_untracked();
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先输入或选择旧数据库路径",
            ))));
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let path_owned = trimmed.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .preview_legacy_import(&path_owned)
                    .map(|preview| {
                        let summary = format!(
                            "检测到：{} 个项目 · {} 个任务 · {} 个会话 · {} 条消息 · {} 条记忆 · {} 个定时任务",
                            preview.counts.projects,
                            preview.counts.tasks,
                            preview.counts.conversations,
                            preview.counts.messages,
                            preview.counts.memories,
                            preview.counts.automations
                        );
                        (summary, preview.warnings.join("；"))
                    })
                    .map_err(|err| err.to_string());
                drop(guard);
                dispatch_ctx.dispatch(SettingsMsg::LegacyImportPreviewReady { result: res }.into());
            });
            return Ok(());
        }
        let preview = self.harness_read().preview_legacy_import(trimmed)?;
        let summary = format!(
            "检测到：{} 个项目 · {} 个任务 · {} 个会话 · {} 条消息 · {} 条记忆 · {} 个定时任务",
            preview.counts.projects,
            preview.counts.tasks,
            preview.counts.conversations,
            preview.counts.messages,
            preview.counts.memories,
            preview.counts.automations
        );
        let warnings = preview.warnings.join("；");
        settings.legacy_preview_ready().set(true);
        settings.legacy_preview_summary().set(summary);
        settings.legacy_preview_warnings().set(warnings);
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
        let settings = store.settings();
        let path = settings.draft_legacy_db_path().get_untracked();
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let path_owned = trimmed.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .execute_legacy_import(&path_owned)
                    .map(|report| {
                        let msg = format!(
                            "导入完成：新增 {} 个项目、{} 个任务、{} 条记忆、{} 个定时任务",
                            report.imported.projects,
                            report.imported.tasks,
                            report.imported.memories,
                            report.imported.automations
                        );
                        let m10 = super::collect_m10_settings_payload(&guard);
                        (msg, Box::new(m10))
                    })
                    .map_err(|err| err.to_string());
                drop(guard);
                dispatch_ctx.dispatch(SettingsMsg::LegacyImportCompleted { result: res }.into());
            });
            return Ok(());
        }
        let report = self.harness_read().execute_legacy_import(trimmed)?;
        settings.legacy_preview_ready().set(false);
        let msg = format!(
            "导入完成：新增 {} 个项目、{} 个任务、{} 条记忆、{} 个定时任务",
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
}

pub(in crate::app) fn migration_run_row_from_record(run: &MigrationRunRecord) -> MigrationRunRow {
    let summary = format!(
        "导入 {} 项目 / {} 任务 / {} 记忆 / {} 定时任务",
        run.counts.projects, run.counts.tasks, run.counts.memories, run.counts.automations
    );
    let status = match run.status.as_str() {
        "completed" => String::from("已完成"),
        "failed" => String::from("失败"),
        "running" => String::from("运行中"),
        other => other.to_owned(),
    };
    MigrationRunRow {
        run_id: run.run_id.clone(),
        source_path: run.source_path.clone(),
        status,
        summary,
        error: run.error_summary.clone().unwrap_or_default(),
    }
}
