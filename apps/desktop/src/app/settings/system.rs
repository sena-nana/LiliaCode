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
                let res = (|| -> Result<(RemoteControlStatus, bool, Option<String>), String> {
                    let current = guard.remote_status().map_err(|e| e.to_string())?;
                    let next_enabled = !current.host_enabled;
                    let attached = next_enabled
                        .then(|| guard.detect_running_service())
                        .flatten();
                    let mut bridge_guard = remote_bridge.lock().unwrap_or_else(|e| e.into_inner());
                    if next_enabled && bridge_guard.is_none() && attached.is_none() {
                        *bridge_guard =
                            Some(guard.start_lan_remote_bridge().map_err(|e| e.to_string())?);
                    }
                    let status = guard
                        .remote_set_host_enabled(next_enabled)
                        .map_err(|e| e.to_string())?;
                    if !next_enabled {
                        bridge_guard.take();
                    }
                    Ok((
                        status,
                        next_enabled,
                        attached.map(|svc| format!("{} (PID {})", svc.bridge_url, svc.pid)),
                    ))
                })();
                let fallback_status = guard.remote_status().ok();
                drop(guard);
                let msg = match res {
                    Ok((status, next_enabled, attached_note)) => SettingsMsg::RemoteSynced {
                        status: Some(status),
                        keep_awake_changed: None,
                        host_enabled_changed: Some(next_enabled),
                        toast: Some((
                            "info",
                            if next_enabled {
                                match attached_note {
                                    Some(note) => format!("已附着到后台服务：{note}"),
                                    None => String::from("已启用远程控制"),
                                }
                            } else {
                                String::from("已停用远程控制")
                            },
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
        let attached = next_enabled
            .then(|| self.harness_read().detect_running_service())
            .flatten();
        if next_enabled && attached.is_none() {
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
        let configured_port = guard.remote_configured_port();
        let home_path = guard.paths().home().to_string_lossy().into_owned();
        drop(guard);
        Self::apply_remote_status(store, &status);
        let settings = store.settings();
        if settings.remote_require_hmac().get_untracked() != require_hmac {
            settings.remote_require_hmac().set(require_hmac);
        }
        if settings.remote_configured_port().get_untracked() != configured_port {
            settings.remote_configured_port().set(configured_port);
            settings
                .draft_remote_port()
                .set(configured_port.to_string());
        } else if settings
            .draft_remote_port()
            .get_untracked()
            .trim()
            .is_empty()
        {
            settings
                .draft_remote_port()
                .set(configured_port.to_string());
        }
        if settings.lilia_home_path().get_untracked() != home_path {
            settings.lilia_home_path().set(home_path);
        }
        Ok(())
    }

    pub(super) fn apply_remote_status(store: Store<WorkbenchStore>, status: &RemoteControlStatus) {
        let shell = store.shell();
        let settings = store.settings();
        let prev_pc_name = shell.remote_pc_name().get_untracked();
        if shell.remote_host_enabled().get_untracked() != status.host_enabled {
            shell.remote_host_enabled().set(status.host_enabled);
        }
        if shell.remote_keep_awake().get_untracked() != status.keep_awake_enabled {
            shell.remote_keep_awake().set(status.keep_awake_enabled);
        }
        if shell.remote_state_label().get_untracked() != status.state {
            shell.remote_state_label().set(status.state.clone());
        }
        if prev_pc_name != status.pc_name {
            shell.remote_pc_name().set(status.pc_name.clone());
        }
        let draft_pc = settings.draft_remote_pc_name().get_untracked();
        if draft_pc.trim().is_empty() || draft_pc == prev_pc_name {
            settings.draft_remote_pc_name().set(status.pc_name.clone());
        }
        if settings.remote_configured_port().get_untracked() != status.configured_port
            && status.configured_port > 0
        {
            settings
                .remote_configured_port()
                .set(status.configured_port);
            settings
                .draft_remote_port()
                .set(status.configured_port.to_string());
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

    pub fn save_remote_pc_name_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let name = store
            .settings()
            .draft_remote_pc_name()
            .get_untracked()
            .trim()
            .to_owned();
        if name.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "主机名称不能为空",
            ))));
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .remote_set_pc_name(&name)
                    .map_err(|err| err.to_string());
                let fallback = guard.remote_status().ok();
                drop(guard);
                let msg = match res {
                    Ok(status) => SettingsMsg::RemoteSynced {
                        status: Some(status),
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: Some(("success", format!("已更新远程主机名称为 `{name}`"))),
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
        let status = self.harness_read().remote_set_pc_name(&name)?;
        Self::apply_remote_status(store, &status);
        self.show_toast(store, "success", format!("已更新远程主机名称为 `{name}`"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn save_remote_port_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let raw = store.settings().draft_remote_port().get_untracked();
        let port = raw
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| {
                DesktopError::Harness(HarnessError::Agent(String::from(
                    "远程端口必须为 1 到 65535 之间的整数",
                )))
            })?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .remote_set_configured_port(port)
                    .map_err(|err| err.to_string());
                let fallback = guard.remote_status().ok();
                drop(guard);
                let msg = match res {
                    Ok(status) => SettingsMsg::RemoteSynced {
                        status: Some(status),
                        keep_awake_changed: None,
                        host_enabled_changed: None,
                        toast: Some(("success", format!("已设置固定远控端口为 {port}"))),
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
        let status = self.harness_read().remote_set_configured_port(port)?;
        Self::apply_remote_status(store, &status);
        self.show_toast(store, "success", format!("已设置固定远控端口为 {port}"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn sync_system_diagnostics(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            std::thread::spawn(move || {
                let (autostart_enabled, autostart_error) =
                    match lilia_platform::is_autostart_enabled(
                        lilia_platform::DEFAULT_AUTOSTART_APP_NAME,
                    ) {
                        Ok(enabled) => (enabled, None),
                        Err(err) => (false, Some(err.to_string())),
                    };
                let keyring_status = lilia_platform::check_keyring_status();
                dispatch_ctx.dispatch(
                    SettingsMsg::SystemDiagnosticsSynced {
                        autostart_enabled,
                        autostart_error,
                        keyring_status,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let (autostart_enabled, autostart_error) = match lilia_platform::is_autostart_enabled(
            lilia_platform::DEFAULT_AUTOSTART_APP_NAME,
        ) {
            Ok(enabled) => (enabled, None),
            Err(err) => (false, Some(err.to_string())),
        };
        let keyring_status = lilia_platform::check_keyring_status();
        Self::apply_system_diagnostics(
            session.store,
            autostart_enabled,
            autostart_error,
            keyring_status,
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn apply_system_diagnostics(
        store: Store<WorkbenchStore>,
        autostart_enabled: bool,
        autostart_error: Option<String>,
        keyring_status: lilia_platform::KeyringStatus,
    ) {
        let settings = store.settings();
        if settings.autostart_enabled().get_untracked() != autostart_enabled {
            settings.autostart_enabled().set(autostart_enabled);
        }
        let err_str = autostart_error.unwrap_or_default();
        if settings.autostart_error().get_untracked() != err_str {
            settings.autostart_error().set(err_str);
        }
        settings.keyring_checked().set(true);
        settings.keyring_available().set(keyring_status.available);
        settings
            .keyring_backend()
            .set(keyring_status.backend_detail);
        settings
            .keyring_error()
            .set(keyring_status.error.unwrap_or_default());
    }

    pub fn toggle_autostart_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        enabled: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        let exe = std::env::current_exe().map_err(|err| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "无法获取当前可执行文件路径：{err}"
            )))
        })?;
        match lilia_platform::set_autostart_enabled(
            lilia_platform::DEFAULT_AUTOSTART_APP_NAME,
            &exe,
            &[],
            enabled,
        ) {
            Ok(()) => {
                let actual = lilia_platform::is_autostart_enabled(
                    lilia_platform::DEFAULT_AUTOSTART_APP_NAME,
                )
                .unwrap_or(enabled);
                settings.autostart_enabled().set(actual);
                settings.autostart_error().set(String::new());
                self.show_toast(
                    store,
                    "info",
                    if actual {
                        "已开启开机自动启动"
                    } else {
                        "已关闭开机自动启动"
                    },
                );
            }
            Err(err) => {
                let msg = err.to_string();
                settings.autostart_error().set(msg.clone());
                self.show_toast(store, "error", format!("设置开机自启失败：{msg}"));
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn check_for_updates_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        settings.update_checking().set(true);
        settings.update_error().set(String::new());
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            std::thread::spawn(move || {
                let outcome = lilia_platform::check_latest_release(env!("CARGO_PKG_VERSION"), None);
                dispatch_ctx.dispatch(SettingsMsg::UpdateCheckCompleted(outcome).into());
            });
            cx.flush_reactive()?;
            return Ok(());
        }
        let outcome = lilia_platform::check_latest_release(env!("CARGO_PKG_VERSION"), None);
        self.handle_update_check_completed(window_id, cx, outcome)
    }

    pub fn handle_update_check_completed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        outcome: lilia_platform::UpdateCheckOutcome,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let settings = store.settings();
        settings.update_checking().set(false);
        settings.update_checked().set(outcome.checked);
        if let Some(info) = outcome.info {
            settings.update_available().set(info.update_available);
            settings
                .update_latest_version()
                .set(info.latest_version.clone());
            settings.update_release_url().set(info.release_url);
            settings
                .update_release_notes()
                .set(info.release_notes.unwrap_or_default());
            settings.update_error().set(String::new());
            if info.update_available {
                self.show_toast(
                    store,
                    "info",
                    format!("发现新版本 v{}", info.latest_version),
                );
            } else {
                self.show_toast(
                    store,
                    "success",
                    format!("当前已是最新版本 v{}", info.current_version),
                );
            }
        } else {
            let err = outcome
                .error
                .unwrap_or_else(|| String::from("未能获取最新版本信息"));
            settings.update_available().set(false);
            settings.update_error().set(err.clone());
            self.show_toast(store, "warning", format!("检查更新失败：{err}"));
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_update_release_url_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        url: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if let Err(err) = lilia_platform::launcher::open_external(trimmed) {
            self.show_toast(store, "error", format!("打开下载页面失败：{err}"));
            cx.flush_reactive()?;
        }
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
