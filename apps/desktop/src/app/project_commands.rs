//! 询问是否运行项目自带的命令，见 `docs/design/project-commands.md`。

use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use super::{DesktopError, LiliaDesktopApp};
use crate::messages::ShellMsg;
use crate::store::{
    ProjectCommandsPrompt, SettingsStoreStoreFields, ShellStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, put_off_plugin_offer,
};

impl LiliaDesktopApp {
    /// Asks about the commands in the directory `store` shows, unless another window asks about the
    /// same project. What is being asked already stays as it is, so that an answer never counts for
    /// something that came up while it was read.
    pub(super) fn refresh_project_commands(&self, store: Store<WorkbenchStore>) {
        let Ok(workspace) = self.window_workspace(store) else {
            return;
        };
        let shown = store.shell().project_commands();
        if shown
            .get_untracked()
            .is_some_and(|prompt| prompt.workspace == workspace)
        {
            return;
        }
        let asked_elsewhere = self.windows.values().any(|session| {
            let shell = session.store.shell();
            shell.window().get_untracked() != workspace.window
                && shell
                    .project_commands()
                    .get_untracked()
                    .is_some_and(|prompt| prompt.workspace.project == workspace.project)
        });
        let requests = if asked_elsewhere {
            Vec::new()
        } else {
            self.harness_read().unanswered_project_commands(&workspace)
        };
        // This window no longer shows what it asked about, so another one may have to.
        if shown.get_untracked().is_some() {
            self.tell_other_windows(WindowId(workspace.window), || {
                ShellMsg::RefreshProjectCommands.into()
            });
        }
        let next = (!requests.is_empty()).then_some(ProjectCommandsPrompt {
            workspace,
            requests,
        });
        if shown.get_untracked() != next {
            if next.is_some() {
                put_off_plugin_offer(store);
            }
            shown.set(next);
        }
    }

    pub(super) fn answer_project_commands(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        allowed: bool,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let Some(prompt) = store.shell().project_commands().get_untracked() else {
            return Ok(());
        };
        store.shell().project_commands().set(None);
        let saved = prompt
            .workspace
            .project
            .as_deref()
            .map_or(Ok(()), |project| {
                let commands = prompt.requests.iter().map(|request| &request.command);
                self.harness_read()
                    .answer_project_commands(project, commands, allowed)
            });
        match saved {
            Ok(()) => {
                // The window may show something else by now.
                let workspace = self.window_workspace(store)?;
                let (hooks, extras) = self.load_hook_rule_rows_and_extras(&workspace);
                store.settings().hook_rules().set(hooks);
                store.settings().hook_extras().set(extras);
                if allowed {
                    self.start_servers(store, workspace);
                }
                self.refresh_project_commands(store);
                self.tell_other_windows(window_id, || ShellMsg::RefreshProjectCommands.into());
            }
            Err(err) => self.show_toast(store, "error", err.to_string()),
        }
        self.offer_due_plugins(window_id);
        cx.flush_reactive()?;
        Ok(())
    }
}
