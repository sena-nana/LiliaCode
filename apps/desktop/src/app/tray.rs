use lilia_platform::tray::{SystemTrayConfig, SystemTrayHandle, TrayEvent};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::StorePath;
use nana_ui_platform::WindowId;
use nana_ui_platform::host::WindowCommand;

use crate::messages::{DesktopMessage, ShellMsg};
use crate::store::{ShellStoreStoreFields, WorkbenchStoreStoreFields};

use super::{DesktopError, LiliaDesktopApp};

impl LiliaDesktopApp {
    pub fn start_system_tray(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        headless_fallback: bool,
    ) {
        if self.tray_handle.is_some() {
            return;
        }
        let remote = self.harness_read().remote_status().ok();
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
                ctx.dispatch(ShellMsg::TrayEventReceived(ev).into());
            }
        }) {
            let status = handle.status();
            self.tray_handle = Some(handle);
            self.set_keep_awake_active(status.keep_awake_enabled);
            if let Some(session) = self.windows.get(&window_id) {
                session
                    .store
                    .shell()
                    .remote_keep_awake()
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
                    .harness_read()
                    .remote_status()
                    .map(|r| r.keep_awake_enabled)
                    .unwrap_or(false);
                let next = !current;
                let _ = self.harness_read().remote_set_keep_awake_enabled(next);
                self.set_keep_awake_active(next);
                self.sync_tray_keep_awake_checked(next);
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    store.shell().remote_keep_awake().set(next);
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
                self.shutdown_tray_and_keep_awake();
                Ok(vec![WindowCommand::Close(window_id)])
            }
        }
    }

    pub(super) fn set_keep_awake_active(&mut self, active: bool) {
        if active {
            if self.keep_awake_guard.is_none() {
                self.keep_awake_guard = lilia_platform::power::KeepAwakeGuard::acquire().ok();
            }
        } else {
            self.keep_awake_guard.take();
        }
    }

    pub(super) fn sync_tray_remote_host_enabled(&self, enabled: bool) {
        if let Some(tray) = &self.tray_handle {
            let _ = tray.set_remote_host_enabled(enabled);
        }
    }

    pub(super) fn sync_tray_keep_awake_checked(&self, checked: bool) {
        if let Some(tray) = &self.tray_handle {
            let _ = tray.set_keep_awake_checked(checked);
        }
    }

    pub(super) fn is_tray_native_active(&self) -> bool {
        self.tray_handle
            .as_ref()
            .is_some_and(|tray| tray.status().native_active)
    }

    pub(super) fn shutdown_tray_and_keep_awake(&mut self) {
        self.keep_awake_guard.take();
        if let Some(tray) = self.tray_handle.take() {
            tray.shutdown();
        }
    }
}
