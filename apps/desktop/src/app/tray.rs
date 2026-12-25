use std::collections::BTreeSet;

use lilia_harness::ConversationRunState;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::StorePath;
use nana_ui::{MenuEntry, RuntimeProgramContext, Tray, TraySupport};
use nana_ui_platform::WindowId;
use nana_ui_platform::host::WindowCommand;

use crate::messages::{DesktopMessage, PendingConfirmAction, ShellMsg};
use crate::store::{
    ConversationStoreStoreFields, LiveStreamStoreStoreFields, ShellStoreStoreFields,
    WorkbenchStoreStoreFields,
};

use super::project_page::Closing;
use super::{DesktopError, LiliaDesktopApp};

const TRAY_TOOLTIP: &str = "LiliaCode";
const TRAY_ICON_PNG: &[u8] = include_bytes!("../../assets/icons/32x32.png");

const MENU_SHOW_WINDOW: u32 = 1001;
const MENU_HIDE_WINDOW: u32 = 1002;
const MENU_TOGGLE_KEEP_AWAKE: u32 = 1003;
const MENU_QUIT: u32 = 1004;
const MENU_NEW_CONVERSATION: u32 = 1005;
const MENU_STATUS_INFO: u32 = 1006;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
    HideWindow,
    NewConversation,
    ToggleKeepAwake,
    Quit,
}

impl TrayEvent {
    pub(crate) fn from_menu_id(id: u32) -> Option<Self> {
        match id {
            MENU_SHOW_WINDOW => Some(Self::ShowWindow),
            MENU_HIDE_WINDOW => Some(Self::HideWindow),
            MENU_NEW_CONVERSATION => Some(Self::NewConversation),
            MENU_TOGGLE_KEEP_AWAKE => Some(Self::ToggleKeepAwake),
            MENU_QUIT => Some(Self::Quit),
            _ => None,
        }
    }
}

pub(super) struct SystemTray {
    context: Option<RuntimeProgramContext<DesktopMessage>>,
    native_active: bool,
    keep_awake_enabled: bool,
    remote_host_enabled: bool,
    running_conversation_count: usize,
}

impl SystemTray {
    fn tooltip_text(&self) -> String {
        if self.running_conversation_count > 0 {
            format!(
                "LiliaCode（{} 个任务运行中）",
                self.running_conversation_count
            )
        } else {
            TRAY_TOOLTIP.to_owned()
        }
    }

    fn menu(&self) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        if self.running_conversation_count > 0 {
            entries.push(
                MenuEntry::item(
                    MENU_STATUS_INFO,
                    format!("{} 个任务运行中", self.running_conversation_count),
                )
                .enabled(false),
            );
            entries.push(MenuEntry::Separator);
        }
        entries.extend([
            MenuEntry::item(MENU_SHOW_WINDOW, "显示 LiliaCode"),
            MenuEntry::item(MENU_HIDE_WINDOW, "隐藏窗口"),
            MenuEntry::item(MENU_NEW_CONVERSATION, "新建会话"),
            MenuEntry::item(
                MENU_TOGGLE_KEEP_AWAKE,
                if self.remote_host_enabled {
                    "保持唤醒（远程服务运行中）"
                } else {
                    "保持唤醒"
                },
            )
            .checked(self.keep_awake_enabled),
            MenuEntry::Separator,
            MenuEntry::item(MENU_QUIT, "退出"),
        ]);
        entries
    }

    fn present(&mut self) {
        let Some(context) = self.context.clone() else {
            return;
        };
        let tray = Tray {
            tooltip: self.tooltip_text(),
            icon_png: TRAY_ICON_PNG.to_vec(),
            menu: self.menu(),
            primary: Some(MENU_SHOW_WINDOW),
            double_click: Some(MENU_SHOW_WINDOW),
            ..Tray::default()
        };
        let support = nana_ui::install_tray(&tray, move || {
            context.dispatch(ShellMsg::TrayActivated.into());
        });
        self.native_active = support != TraySupport::Unavailable;
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        if self.context.is_some() {
            nana_ui::remove_tray();
        }
    }
}

impl LiliaDesktopApp {
    pub fn start_system_tray(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        headless_fallback: bool,
    ) {
        if self.tray.is_some() {
            return;
        }
        let remote = self.harness_read().remote_status().ok();
        let keep_awake_enabled = remote.as_ref().is_some_and(|r| r.keep_awake_enabled);
        let mut tray = SystemTray {
            context: context.filter(|_| !headless_fallback).cloned(),
            native_active: false,
            keep_awake_enabled,
            remote_host_enabled: remote.as_ref().is_some_and(|r| r.host_enabled),
            running_conversation_count: 0,
        };
        tray.present();
        self.tray = Some(tray);
        self.set_keep_awake_active(keep_awake_enabled);
        if let Some(session) = self.windows.get(&window_id) {
            session
                .store
                .shell()
                .remote_keep_awake()
                .set(keep_awake_enabled);
        }
    }

    pub(super) fn handle_tray_activations(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        let mut commands = Vec::new();
        for event in nana_ui::take_menu_activations()
            .into_iter()
            .filter_map(TrayEvent::from_menu_id)
        {
            commands.extend(self.handle_tray_event(window_id, cx, event)?);
            if event == TrayEvent::Quit {
                break;
            }
        }
        Ok(commands)
    }

    pub fn handle_tray_event(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        event: TrayEvent,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        match event {
            TrayEvent::ShowWindow => {
                self.ui.hidden_windows.remove(&window_id);
                Ok(vec![
                    WindowCommand::SetSkipTaskbar {
                        id: window_id,
                        skip_taskbar: false,
                    },
                    WindowCommand::SetMinimized {
                        id: window_id,
                        minimized: false,
                    },
                    WindowCommand::Focus(window_id),
                ])
            }
            TrayEvent::HideWindow => {
                self.ui.hidden_windows.insert(window_id);
                Ok(vec![
                    WindowCommand::SetMinimized {
                        id: window_id,
                        minimized: true,
                    },
                    WindowCommand::SetSkipTaskbar {
                        id: window_id,
                        skip_taskbar: true,
                    },
                ])
            }
            TrayEvent::NewConversation => {
                self.ui.hidden_windows.remove(&window_id);
                let active_project = self
                    .windows
                    .get(&window_id)
                    .map(|s| s.store.shell().active_project_id().get_untracked())
                    .unwrap_or_default();
                self.new_conversation_in_project(window_id, cx, &active_project)?;
                Ok(vec![
                    WindowCommand::SetSkipTaskbar {
                        id: window_id,
                        skip_taskbar: false,
                    },
                    WindowCommand::SetMinimized {
                        id: window_id,
                        minimized: false,
                    },
                    WindowCommand::Focus(window_id),
                ])
            }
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
                self.ui.quitting = true;
                match self.next_to_quit().filter(|next| *next != window_id) {
                    Some(next) => {
                        self.tasks.dispatch(next, ShellMsg::CloseToQuit);
                        Ok(Vec::new())
                    }
                    None => Ok(self.close_to_quit(window_id, cx)),
                }
            }
        }
    }

    /// The main window goes last.
    pub(super) fn next_to_quit(&self) -> Option<WindowId> {
        let windows = self.windows.keys().copied();
        windows.max_by_key(|id| (*id != WindowId::PRIMARY, id.0))
    }

    pub(super) fn close_to_quit(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Vec<WindowCommand> {
        if !self.ui.quitting {
            return Vec::new();
        }
        self.save_all_typed(window_id, cx);
        if self.waits_to_close(window_id, Closing::Quit) {
            self.show_saving(window_id, cx);
            return Vec::new();
        }
        self.quit_or_ask(window_id, cx)
    }

    pub(super) fn quit_or_ask(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Vec<WindowCommand> {
        if !self.waits_for_others_to_quit(window_id)
            && self.window_has_active_work(window_id, Some(cx))
            && self
                .request_confirm(
                    window_id,
                    cx,
                    PendingConfirmAction::ConfirmCloseWindow(window_id),
                )
                .is_ok()
        {
            self.ui.hidden_windows.remove(&window_id);
            return vec![
                WindowCommand::SetSkipTaskbar {
                    id: window_id,
                    skip_taskbar: false,
                },
                WindowCommand::SetMinimized {
                    id: window_id,
                    minimized: false,
                },
                WindowCommand::Focus(window_id),
            ];
        }
        self.close_in_turn(window_id)
    }

    /// A window opened while the main one was being asked still has to go first.
    pub(super) fn close_in_turn(&mut self, window_id: WindowId) -> Vec<WindowCommand> {
        if self.waits_for_others_to_quit(window_id)
            && let Some(next) = self.next_to_quit()
        {
            self.tasks.dispatch(next, ShellMsg::CloseToQuit);
            return Vec::new();
        }
        vec![WindowCommand::Close(window_id)]
    }

    fn waits_for_others_to_quit(&self, window_id: WindowId) -> bool {
        self.ui.quitting
            && window_id == WindowId::PRIMARY
            && self.next_to_quit() != Some(WindowId::PRIMARY)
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

    pub(super) fn sync_tray_remote_host_enabled(&mut self, enabled: bool) {
        if let Some(tray) = &mut self.tray {
            tray.remote_host_enabled = enabled;
            tray.present();
        }
    }

    pub(super) fn sync_tray_keep_awake_checked(&mut self, checked: bool) {
        if let Some(tray) = &mut self.tray {
            tray.keep_awake_enabled = checked;
            tray.present();
        }
    }

    pub(super) fn sync_tray_running_count(&mut self) {
        let mut running = BTreeSet::new();
        for session in self.windows.values() {
            let live = session.store.conversation().live();
            running.extend(live.generating_conversation_ids().get_untracked());
            // Also those whose window has closed.
            session.store.shell().conversations().with(|rows| {
                let rows = rows.iter();
                let rows = rows.filter(|row| row.run_state == ConversationRunState::Running);
                running.extend(rows.map(|row| row.id.clone()));
            });
        }
        let count = running.len();
        if let Some(tray) = &mut self.tray
            && tray.running_conversation_count != count
        {
            tray.running_conversation_count = count;
            tray.present();
        }
    }

    pub(super) fn is_tray_native_active(&self) -> bool {
        self.tray.as_ref().is_some_and(|tray| tray.native_active)
    }

    #[cfg(test)]
    pub(crate) fn tray_menu(&self) -> Vec<MenuEntry> {
        self.tray.as_ref().map(SystemTray::menu).unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn set_tray_native_active_for_test(&mut self, active: bool) {
        if let Some(tray) = &mut self.tray {
            tray.native_active = active;
        } else {
            self.tray = Some(SystemTray {
                context: None,
                native_active: active,
                keep_awake_enabled: false,
                remote_host_enabled: false,
                running_conversation_count: 0,
            });
        }
    }

    pub(super) fn shutdown_tray_and_keep_awake(&mut self) {
        self.keep_awake_guard.take();
        self.tray.take();
    }
}
