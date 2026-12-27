use nana_ui::runtime::AppContext;
use nana_ui_platform::{QuitReason, QuitReply, WindowId};

use crate::messages::ShellMsg;
use crate::store::unsaved_files;

use super::LiliaDesktopApp;
use super::tray::main_last;

impl LiliaDesktopApp {
    /// Goes the way of the tray's quit, unless the session ends: that waits for nobody's answer
    /// while no file would be lost, and asks first where one would.
    pub(crate) fn begin_quit<'a>(
        &mut self,
        reason: QuitReason,
        windows: impl Iterator<Item = (WindowId, &'a mut AppContext)>,
    ) {
        self.ui.quit_reason = reason;
        self.ui.saves_before_quit = reason == QuitReason::SessionEnd;
        let next = if self.ui.saves_before_quit {
            self.save_typed_once(windows);
            let Some(unsaved) = main_last(self.windows_with_unsaved_files()) else {
                return;
            };
            Some(unsaved)
        } else {
            self.next_to_quit()
        };
        self.ui.quitting.get_or_insert_default();
        if let Some(next) = next {
            self.tasks.dispatch(next, ShellMsg::CloseToQuit);
        }
    }

    /// Saves what was typed while the end of the session waited, until there is nothing new.
    pub(crate) fn save_before_quit<'a>(
        &mut self,
        windows: impl Iterator<Item = (WindowId, &'a mut AppContext)>,
    ) {
        if self.ui.saves_before_quit && !self.tasks.is_saving() {
            self.save_typed_once(windows);
        }
    }

    fn save_typed_once<'a>(
        &mut self,
        windows: impl Iterator<Item = (WindowId, &'a mut AppContext)>,
    ) {
        for (id, cx) in windows {
            self.save_all_typed(id, cx);
        }
        self.persistence.flush_all_sync();
        self.ui.saves_before_quit = self.tasks.is_saving();
    }

    /// Where the last quit request stands. One that the user has a say in is called off: the
    /// application then ends by itself, with its last window.
    pub(crate) fn quit_answer(&self) -> QuitReply {
        if self.windows.is_empty() {
            return QuitReply::Proceed;
        }
        if self.windows_with_unsaved_files().next().is_some() {
            return QuitReply::Cancel {
                reason: "有文件没有保存".into(),
            };
        }
        if self.ui.quit_reason != QuitReason::SessionEnd {
            return QuitReply::Cancel {
                reason: "正在退出".into(),
            };
        }
        if self.ui.saves_before_quit {
            return QuitReply::Later {
                reason: "正在保存".into(),
            };
        }
        QuitReply::Proceed
    }

    fn windows_with_unsaved_files(&self) -> impl Iterator<Item = WindowId> {
        let windows = self.windows.iter();
        let unsaved = windows.filter(|(_, session)| !unsaved_files(session.store).is_empty());
        unsaved.map(|(id, _)| *id)
    }
}
