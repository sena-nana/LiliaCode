//! 询问是否运行项目自带的命令，见 `docs/design/project-commands.md`。

use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use lilia_harness::{HarnessError, WindowWorkspace};

use super::coding::project_workspace_root;
use super::{DesktopError, LiliaDesktopApp, active_workspace_id};
use crate::messages::ShellMsg;
use crate::store::{
    CodeHints, FilesStoreStoreFields, ProjectCommandsPrompt, SettingsStoreStoreFields,
    ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    put_off_plugin_offer,
};

impl LiliaDesktopApp {
    /// Asks about the commands in the directory `store` shows, unless another window asks about the
    /// same project. What is being asked already stays as it is, so that an answer never counts for
    /// something that came up while it was read.
    pub(super) fn refresh_project_commands(&self, store: Store<WorkbenchStore>) {
        let Ok(workspace) = self.window_workspace(store) else {
            return;
        };
        self.show_code_hints(store, &workspace);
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
        let files = store.tools().files();
        let next = (!requests.is_empty()).then(|| ProjectCommandsPrompt {
            code_hints: files.code_hints().get_untracked() == CodeHints::Unanswered
                && !files.code_hint_extensions().get_untracked().is_empty(),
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

    fn show_code_hints(&self, store: Store<WorkbenchStore>, workspace: &WindowWorkspace) {
        let harness = self.harness_read();
        let project = workspace.project.as_deref();
        let next = match project.map(|project| harness.code_hints(project)) {
            Some(None) => CodeHints::Unanswered,
            Some(Some(true)) => CodeHints::On,
            Some(Some(false)) | None => CodeHints::Off,
        };
        let configs = harness.lsp_manager().configs();
        drop(harness);
        let extensions: Vec<String> = configs
            .into_iter()
            .filter(|config| config.enabled)
            .flat_map(|config| config.extensions)
            .map(|extension| extension.trim_start_matches('.').to_ascii_lowercase())
            .collect();
        let files = store.tools().files();
        if files.code_hint_extensions().get_untracked() != extensions {
            files.code_hint_extensions().set(extensions);
        }
        if files.code_hints().get_untracked() == next {
            return;
        }
        files.code_hints().set(next);
        if next == CodeHints::On {
            // The files of another project may still be open.
            if files.open_files_project_id().get_untracked() == active_workspace_id(store) {
                let _ = self.sync_active_buffer_to_lsp(WindowId(workspace.window), None);
            }
        } else {
            files.lsp_diagnostics().set(Vec::new());
            files.lsp_completions().set(Vec::new());
            files.lsp_references().set(Vec::new());
            files.lsp_hover_contents().set(String::new());
        }
    }

    pub(super) fn shows_code_hints(&self, window_id: WindowId) -> bool {
        self.windows.get(&window_id).is_some_and(|session| {
            session.store.tools().files().code_hints().get_untracked() == CodeHints::On
        })
    }

    pub(super) fn set_code_hints(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        allowed: bool,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|session| session.store) else {
            return Ok(());
        };
        let Some(project) = self.window_workspace(store)?.project else {
            return Ok(());
        };
        let saved = self.harness_read().set_code_hints(&project, allowed);
        match saved {
            Ok(()) => {
                self.refresh_project_commands(store);
                self.tell_other_windows(window_id, || ShellMsg::RefreshProjectCommands.into());
            }
            Err(err) => self.show_toast(store, "error", err.to_string()),
        }
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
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
        let saved: Result<(), HarnessError> =
            prompt
                .workspace
                .project
                .as_deref()
                .map_or(Ok(()), |project| {
                    let commands = prompt.requests.iter().map(|request| &request.command);
                    let harness = self.harness_read();
                    // It may have been removed since.
                    let projects = harness.list_projects()?;
                    if !projects
                        .iter()
                        .any(|it| project_workspace_root(it).as_deref() == Some(project))
                    {
                        return Ok(());
                    }
                    harness.answer_project_commands(project, commands, allowed)?;
                    // The user may have answered in another window since.
                    if prompt.code_hints && harness.code_hints(project).is_none() {
                        harness.set_code_hints(project, allowed)?;
                    }
                    Ok(())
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
        self.offer_due_plugins(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }
}
