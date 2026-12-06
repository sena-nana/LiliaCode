use std::io::Read;
use std::path::{Path, PathBuf};

use lilia_harness::{HarnessError, LiliaHarnessRuntime, Project, ProjectId, WorkspaceSandbox};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::messages::{CodingMsg, DesktopMessage, GitRefreshPayload, PendingConfirmAction};
use crate::store::{
    DiffFileRow, GitStatusEntryRow, LspDiagnosticRow, ShellStoreStoreFields, ToolsStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, WorkspaceFileEntryRow,
    diff_file_rows_from_result_with_truncated, git_status_entries_from_snapshot_with_truncated,
    git_status_summary_text,
};

use super::file_dialog::FileDialogPurpose;
use super::{DesktopError, LiliaDesktopApp, has_bound_workspace};

impl LiliaDesktopApp {
    pub(super) fn handle_coding_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: CodingMsg,
    ) -> Result<(), DesktopError> {
        match message {
            CodingMsg::SelectWorkspaceFile(path) => {
                self.select_workspace_file_with_ctx(window_id, cx, context, &path)
            }
            CodingMsg::RefreshWorkspaceFiles => {
                self.refresh_workspace_files_with_ctx(window_id, cx, context)
            }
            CodingMsg::RefreshDiff => self.refresh_diff_with_ctx(window_id, cx, context),
            CodingMsg::MarkWorkspaceFileDirty => self.mark_workspace_file_dirty(window_id, cx),
            CodingMsg::ReplaceSelectedFileContent(content) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().selected_file_content().set(content);
                }
                self.mark_workspace_file_dirty(window_id, cx)
            }
            CodingMsg::SaveWorkspaceFile => self.save_workspace_file(window_id, cx, context),
            CodingMsg::ToggleNewFileForm => self.toggle_new_file_form(window_id, cx),
            CodingMsg::CreateWorkspaceFile => {
                self.create_workspace_file_with_ctx(window_id, cx, context)
            }
            CodingMsg::SetDiffViewStaged(staged) => {
                self.set_diff_view_staged(window_id, cx, staged)
            }
            CodingMsg::GitStageFile(path) => {
                self.git_stage_file_with_ctx(window_id, cx, context, &path)
            }
            CodingMsg::GitUnstageFile(path) => {
                self.git_unstage_file_with_ctx(window_id, cx, context, &path)
            }
            CodingMsg::GitStageHunk { path, hunk_index } => {
                self.git_stage_hunk_with_ctx(window_id, cx, context, &path, hunk_index)
            }
            CodingMsg::GitUnstageHunk { path, hunk_index } => {
                self.git_unstage_hunk_with_ctx(window_id, cx, context, &path, hunk_index)
            }
            CodingMsg::GitStageAll => self.git_stage_all_with_ctx(window_id, cx, context),
            CodingMsg::GitUnstageAll => self.git_unstage_all_with_ctx(window_id, cx, context),
            CodingMsg::LoadUntrackedDiffPreview(rel_path) => {
                self.load_untracked_diff_preview_with_ctx(window_id, cx, context, &rel_path)
            }
            CodingMsg::UntrackedDiffPreviewLoaded {
                project_id,
                rel_path,
                lines,
                is_binary,
                truncated,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    store.tools().untracked_preview_path().set(rel_path);
                    store.tools().untracked_preview_lines().set(lines);
                    store.tools().untracked_preview_binary().set(is_binary);
                    store.tools().untracked_preview_truncated().set(truncated);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::GitCommitChanges => self.git_commit_changes_with_ctx(window_id, cx, context),
            CodingMsg::GitCheckoutBranch(branch) => {
                self.git_checkout_branch_with_ctx(window_id, cx, context, &branch, false)
            }
            CodingMsg::ToggleNewBranchForm => self.toggle_new_branch_form(window_id, cx),
            CodingMsg::GitCreateBranch => {
                let name = self
                    .windows
                    .get(&window_id)
                    .map(|s| s.store.tools().draft_new_branch_name().get_untracked())
                    .unwrap_or_default();
                self.git_checkout_branch_with_ctx(window_id, cx, context, &name, true)
            }
            CodingMsg::SelectWorkspaceDir(path) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .selected_dir_path()
                        .set(path.trim().to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            CodingMsg::ToggleNewDirForm => self.toggle_new_dir_form(window_id, cx),
            CodingMsg::CreateWorkspaceDir => {
                self.create_workspace_dir_with_ctx(window_id, cx, context)
            }
            CodingMsg::WorkspaceDirCreated {
                project_id,
                rel_path,
                files,
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        store.tools().draft_new_dir_path().set(String::new());
                        store.tools().new_dir_form_open().set(false);
                        if store.shell().active_project_id().get_untracked() == project_id {
                            let truncated = files.len() >= MAX_WORKSPACE_FILE_ENTRIES;
                            store.tools().workspace_files_truncated().set(truncated);
                            store.tools().workspace_files().set(files);
                            store.tools().selected_dir_path().set(rel_path.clone());
                            self.refresh_diff_with_ctx(window_id, cx, context)?;
                        }
                        if let Some(session) = self.windows.get(&window_id) {
                            self.show_toast(
                                session.store,
                                "success",
                                format!("已新建文件夹：{rel_path}"),
                            );
                        }
                    }
                    Err(err) => {
                        self.show_toast(store, "error", err);
                    }
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::StartRenameWorkspacePath(path) => {
                self.start_rename_workspace_path(window_id, cx, &path)
            }
            CodingMsg::CancelRenameWorkspacePath => {
                self.cancel_rename_workspace_path(window_id, cx)
            }
            CodingMsg::CommitRenameWorkspacePath => {
                self.rename_workspace_path_with_ctx(window_id, cx, context)
            }
            CodingMsg::WorkspacePathRenamed {
                project_id,
                from_rel,
                to_rel,
                is_dir,
                files,
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        store.tools().rename_path_target().set(String::new());
                        store.tools().draft_rename_path().set(String::new());
                        if store.shell().active_project_id().get_untracked() == project_id {
                            let truncated = files.len() >= MAX_WORKSPACE_FILE_ENTRIES;
                            store.tools().workspace_files_truncated().set(truncated);
                            store.tools().workspace_files().set(files);
                            Self::update_paths_after_rename(store, &from_rel, &to_rel, is_dir);
                            self.refresh_diff_with_ctx(window_id, cx, context)?;
                        }
                        if let Some(session) = self.windows.get(&window_id) {
                            self.show_toast(
                                session.store,
                                "success",
                                format!("已重命名：{from_rel} → {to_rel}"),
                            );
                        }
                    }
                    Err(err) => {
                        self.show_toast(store, "error", err);
                    }
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::WorkspaceDirDeleted {
                project_id,
                rel_path,
                files,
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        if store.shell().active_project_id().get_untracked() == project_id {
                            Self::clear_paths_under_deleted_dir(store, &rel_path);
                            let truncated = files.len() >= MAX_WORKSPACE_FILE_ENTRIES;
                            store.tools().workspace_files_truncated().set(truncated);
                            store.tools().workspace_files().set(files);
                            self.refresh_diff_with_ctx(window_id, cx, context)?;
                        }
                        if let Some(session) = self.windows.get(&window_id) {
                            self.show_toast(
                                session.store,
                                "info",
                                format!("已删除文件夹：{rel_path}"),
                            );
                        }
                    }
                    Err(err) => {
                        self.show_toast(store, "error", err);
                    }
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::LspDiagnosticsUpdated {
                project_id,
                diagnostics,
            } => self.handle_lsp_diagnostics_updated(window_id, cx, &project_id, diagnostics),
            CodingMsg::SetSubagentsSubtab(subtab) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .subagents_subtab()
                        .set(subtab.to_owned());
                    let _ = cx.flush_reactive();
                }
                Ok(())
            }
            CodingMsg::ExportTrajectoryJsonl => {
                self.export_trajectory_jsonl_with_ctx(window_id, cx, context)
            }
            CodingMsg::TrajectoryExportPrepared { jsonl, file_name } => {
                self.request_file_dialog(
                    window_id,
                    FileDialogPurpose::TrajectoryExport { jsonl, file_name },
                );
                Ok(())
            }
            CodingMsg::TrajectoryExportCompleted { result } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(Some(display)) => {
                        self.show_toast(store, "success", format!("已导出执行轨迹：{display}"));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        self.show_toast(store, "error", err);
                    }
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::AbortSubagent(sub_id) => self.abort_subagent(window_id, cx, &sub_id),
            CodingMsg::ToggleSubagentTranscript(sub_id) => {
                self.toggle_subagent_transcript(window_id, cx, &sub_id)
            }
            CodingMsg::WorkspaceFilesLoaded { project_id, files } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    let truncated = files.len() >= MAX_WORKSPACE_FILE_ENTRIES;
                    if store.tools().workspace_files_truncated().get_untracked() != truncated {
                        store.tools().workspace_files_truncated().set(truncated);
                    }
                    if store.tools().workspace_files().get_untracked() != files {
                        store.tools().workspace_files().set(files);
                    }
                }
                cx.flush_reactive()?;
                Ok(())
            }
            CodingMsg::WorkspaceFileAutoReloaded {
                project_id,
                rel_path,
                content,
                truncated,
                readonly,
                language,
                diagnostics,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id
                    && store.tools().selected_file_path().get_untracked() == rel_path
                    && !store.tools().selected_file_dirty().get_untracked()
                {
                    if store.tools().selected_file_content().get_untracked() != content {
                        store.tools().selected_file_content().set(content);
                    }
                    store.tools().selected_file_truncated().set(truncated);
                    store.tools().selected_file_readonly().set(readonly);
                    store.tools().selected_file_language().set(language);
                    if let Some(rows) = diagnostics
                        && store.tools().lsp_diagnostics().get_untracked() != rows
                    {
                        store.tools().lsp_diagnostics().set(rows);
                    }
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::WorkspaceFileLoaded {
                project_id,
                rel_path,
                content,
                truncated,
                readonly,
                language,
                diagnostics,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    store.tools().selected_file_path().set(rel_path);
                    store.tools().selected_file_content().set(content);
                    store.tools().selected_file_truncated().set(truncated);
                    store.tools().selected_file_dirty().set(false);
                    store.tools().selected_file_readonly().set(readonly);
                    store.tools().selected_file_language().set(language);
                    if let Some(rows) = diagnostics
                        && store.tools().lsp_diagnostics().get_untracked() != rows
                    {
                        store.tools().lsp_diagnostics().set(rows);
                    }
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::WorkspaceFileLoadFailed { error } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    self.show_toast(store, "error", error);
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(())
            }
            CodingMsg::WorkspaceFileSaved {
                project_id,
                rel_path,
                diagnostics,
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        if store.shell().active_project_id().get_untracked() == project_id {
                            if store.tools().selected_file_path().get_untracked() == rel_path {
                                store.tools().selected_file_dirty().set(false);
                            }
                            if let Some(rows) = diagnostics
                                && store.tools().lsp_diagnostics().get_untracked() != rows
                            {
                                store.tools().lsp_diagnostics().set(rows);
                            }
                        }
                        self.show_toast(store, "success", format!("已保存文件：{rel_path}"));
                        self.refresh_diff_with_ctx(window_id, cx, context)?;
                    }
                    Err(err) => {
                        self.show_toast(store, "error", err);
                    }
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::WorkspaceFileCreated {
                project_id,
                rel_path,
                files,
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        store.tools().draft_new_file_path().set(String::new());
                        store.tools().new_file_form_open().set(false);
                        if store.shell().active_project_id().get_untracked() == project_id {
                            store.tools().workspace_files().set(files);
                            self.select_workspace_file_with_ctx(window_id, cx, context, &rel_path)?;
                            self.refresh_diff_with_ctx(window_id, cx, context)?;
                        }
                        if let Some(session) = self.windows.get(&window_id) {
                            self.show_toast(
                                session.store,
                                "success",
                                format!("已新建文件：{rel_path}"),
                            );
                        }
                    }
                    Err(err) => {
                        self.show_toast(store, "error", err);
                    }
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::WorkspaceFileDeleted {
                project_id,
                rel_path,
                files,
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        if store.shell().active_project_id().get_untracked() == project_id {
                            if store.tools().selected_file_path().get_untracked() == rel_path {
                                store.tools().selected_file_path().set(String::new());
                                store.tools().selected_file_content().set(String::new());
                                store.tools().selected_file_dirty().set(false);
                                store.tools().selected_file_readonly().set(false);
                                store.tools().selected_file_truncated().set(false);
                                store.tools().selected_file_language().set(String::new());
                            }
                            store.tools().workspace_files().set(files);
                            self.refresh_diff_with_ctx(window_id, cx, context)?;
                        }
                        if let Some(session) = self.windows.get(&window_id) {
                            self.show_toast(
                                session.store,
                                "info",
                                format!("已删除文件：{rel_path}"),
                            );
                        }
                    }
                    Err(err) => {
                        self.show_toast(store, "error", err);
                    }
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::GitStateRefreshed { project_id, result } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    match result {
                        Ok(payload) => Self::apply_git_payload(store, *payload),
                        Err(err) => Self::clear_git_state(store, err),
                    }
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::GitActionCompleted {
                project_id,
                toast_tone,
                toast_msg,
                git,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    match git {
                        Ok(payload) => {
                            if toast_tone == "success"
                                && store.tools().new_branch_form_open().get_untracked()
                                && !store
                                    .tools()
                                    .draft_new_branch_name()
                                    .get_untracked()
                                    .trim()
                                    .is_empty()
                                && payload.branch
                                    == store.tools().draft_new_branch_name().get_untracked().trim()
                            {
                                store.tools().draft_new_branch_name().set(String::new());
                                store.tools().new_branch_form_open().set(false);
                            }
                            Self::apply_git_payload(store, *payload);
                        }
                        Err(err) => Self::clear_git_state(store, err),
                    }
                }
                self.show_toast(store, toast_tone, toast_msg);
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::GitCommitCompleted {
                project_id,
                committed,
                toast_tone,
                toast_msg,
                git,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if committed {
                    store.tools().draft_commit_message().set(String::new());
                }
                if store.shell().active_project_id().get_untracked() == project_id {
                    match git {
                        Ok(payload) => Self::apply_git_payload(store, *payload),
                        Err(err) => Self::clear_git_state(store, err),
                    }
                }
                self.show_toast(store, toast_tone, toast_msg);
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
        }
    }

    pub fn refresh_diff(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.refresh_diff_with_ctx(window_id, cx, None)
    }

    pub(super) fn refresh_diff_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = store.shell().active_project_id().get_untracked();
        if project_id.is_empty() {
            Self::clear_git_state(store, String::from("请选择包含工作区的项目以查看差异"));
            cx.flush_reactive()?;
            return Ok(());
        }

        let parsed_project = ProjectId::new(&project_id).map_err(HarnessError::from)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let result = {
                    let guard = harness.read().expect("harness lock poisoned");
                    compute_git_refresh_payload(&guard, &parsed_project).map(Box::new)
                };
                dispatch_ctx.dispatch(CodingMsg::GitStateRefreshed { project_id, result }.into());
            });
            return Ok(());
        }

        let payload = {
            let guard = self.harness_read();
            compute_git_refresh_payload(&guard, &parsed_project)
        };
        match payload {
            Ok(data) => {
                Self::apply_git_payload(store, data);
                cx.flush_reactive()?;
                Ok(())
            }
            Err(err) => {
                Self::clear_git_state(store, err.clone());
                cx.flush_reactive()?;
                Err(DesktopError::Harness(HarnessError::Agent(err)))
            }
        }
    }

    pub fn refresh_workspace_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.refresh_workspace_files_with_ctx(window_id, cx, None)
    }

    pub(super) fn refresh_workspace_files_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let open_clean_path = (!store.tools().selected_file_dirty().get_untracked())
            .then(|| store.tools().selected_file_path().get_untracked())
            .filter(|path| !path.trim().is_empty());
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let root = self.active_workspace_root(store)?;
            let lsp_manager = self.harness_read().lsp_manager();
            std::thread::spawn(move || {
                let files = match root.as_deref() {
                    Some(dir) if dir.is_dir() => collect_workspace_files(dir),
                    _ => Vec::new(),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFilesLoaded {
                        project_id: active_project.clone(),
                        files,
                    }
                    .into(),
                );
                if let (Some(dir), Some(rel_path)) = (root.filter(|d| d.is_dir()), open_clean_path)
                    && let Ok((content, truncated, readonly, language)) =
                        read_workspace_file_payload(&dir, &rel_path)
                {
                    let diagnostics = if !readonly && !active_project.is_empty() {
                        WorkspaceSandbox::new(&dir).ok().and_then(|sandbox| {
                            collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &rel_path, false)
                        })
                    } else {
                        None
                    };
                    dispatch_ctx.dispatch(
                        CodingMsg::WorkspaceFileAutoReloaded {
                            project_id: active_project,
                            rel_path,
                            content,
                            truncated,
                            readonly,
                            language,
                            diagnostics,
                        }
                        .into(),
                    );
                }
            });
            return Ok(());
        }
        self.refresh_workspace_files_in_store(store)?;
        if let Some(rel_path) = open_clean_path
            && let Some(dir) = self.active_workspace_root(store)?.filter(|d| d.is_dir())
            && let Ok((content, truncated, readonly, language)) =
                read_workspace_file_payload(&dir, &rel_path)
        {
            store.tools().selected_file_content().set(content);
            store.tools().selected_file_truncated().set(truncated);
            store.tools().selected_file_readonly().set(readonly);
            store.tools().selected_file_language().set(language);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn select_workspace_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        self.select_workspace_file_with_ctx(window_id, cx, None, rel_path)
    }

    pub(super) fn select_workspace_file_force(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        self.select_workspace_file_impl(window_id, cx, None, rel_path, true)
    }

    pub(super) fn select_workspace_file_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        self.select_workspace_file_impl(window_id, cx, context, rel_path, false)
    }

    fn select_workspace_file_impl(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rel_path: &str,
        force_discard_dirty: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let trimmed = rel_path.trim().to_owned();
        if !force_discard_dirty && store.tools().selected_file_dirty().get_untracked() {
            let current_path = store.tools().selected_file_path().get_untracked();
            if !current_path.is_empty() {
                if current_path == trimmed {
                    return Ok(());
                }
                return self.request_confirm(
                    window_id,
                    cx,
                    PendingConfirmAction::DiscardUnsavedFileAndSelect(trimmed),
                );
            }
        }
        if trimmed.is_empty() {
            store.tools().selected_file_path().set(String::new());
            store.tools().selected_file_content().set(String::new());
            store.tools().selected_file_truncated().set(false);
            store.tools().selected_file_dirty().set(false);
            store.tools().selected_file_readonly().set(false);
            store.tools().selected_file_language().set(String::new());
            cx.flush_reactive()?;
            return Ok(());
        }
        if !store.tools().selected_dir_path().get_untracked().is_empty() {
            store.tools().selected_dir_path().set(String::new());
        }

        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || match read_workspace_file_payload(&root, &trimmed) {
                Ok((content, truncated, readonly, language)) => {
                    let diagnostics = if !readonly && !active_project.is_empty() {
                        WorkspaceSandbox::new(&root).ok().and_then(|sandbox| {
                            collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &trimmed, false)
                        })
                    } else {
                        None
                    };
                    dispatch_ctx.dispatch(
                        CodingMsg::WorkspaceFileLoaded {
                            project_id: active_project,
                            rel_path: trimmed,
                            content,
                            truncated,
                            readonly,
                            language,
                            diagnostics,
                        }
                        .into(),
                    );
                }
                Err(error) => {
                    dispatch_ctx.dispatch(CodingMsg::WorkspaceFileLoadFailed { error }.into());
                }
            });
            return Ok(());
        }

        let (content, truncated, readonly, language) = read_workspace_file_payload(&root, &trimmed)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;

        store.tools().selected_file_path().set(trimmed);
        store.tools().selected_file_content().set(content);
        store.tools().selected_file_truncated().set(truncated);
        store.tools().selected_file_dirty().set(false);
        store.tools().selected_file_readonly().set(readonly);
        store.tools().selected_file_language().set(language);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_diff_layout(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let next = !session.store.shell().diff_split_layout().get_untracked();
        session.store.shell().diff_split_layout().set(next);
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_git_passive(
        &self,
        store: Store<WorkbenchStore>,
        active_project_id: &str,
    ) -> Result<(), DesktopError> {
        let projects = self.harness_read().list_projects()?;
        self.sync_git_with_projects(store, &projects, active_project_id);
        Ok(())
    }

    pub(super) fn active_workspace_root(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<Option<PathBuf>, DesktopError> {
        let active_project_id = store.shell().active_project_id().get_untracked();
        if active_project_id.is_empty() {
            return Ok(None);
        }
        let projects = self.harness_read().list_projects()?;
        Ok(projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root))
    }

    pub(super) fn refresh_workspace_files_in_store(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let projects = self.harness_read().list_projects()?;
        let active_project_id = store.shell().active_project_id().get_untracked();
        self.sync_workspace_files_with_projects(store, &projects, &active_project_id);
        Ok(())
    }

    pub(super) fn sync_workspace_files_with_projects(
        &self,
        store: Store<WorkbenchStore>,
        projects: &[Project],
        active_project_id: &str,
    ) {
        let root = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root);
        let (entries, truncated) = match root {
            Some(dir) if dir.is_dir() => collect_workspace_files_with_truncated(&dir),
            _ => (Vec::new(), false),
        };
        if store.tools().workspace_files_truncated().get_untracked() != truncated {
            store.tools().workspace_files_truncated().set(truncated);
        }
        if store.tools().workspace_files().get_untracked() != entries {
            store.tools().workspace_files().set(entries);
        }
    }

    pub(super) fn sync_git_with_projects(
        &self,
        store: Store<WorkbenchStore>,
        projects: &[Project],
        active_project_id: &str,
    ) {
        let Some(project) = projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
        else {
            Self::clear_git_state(store, String::from("请选择包含工作区的项目以查看 Git 状态"));
            return;
        };
        if !has_bound_workspace(project) {
            Self::clear_git_state(store, String::from("当前项目未绑定工作区路径"));
            return;
        }
        let payload = {
            let guard = self.harness_read();
            compute_git_refresh_payload(&guard, &project.id)
        };
        match payload {
            Ok(data) => Self::apply_git_payload(store, data),
            Err(err) => Self::clear_git_state(store, err),
        }
    }

    fn apply_git_payload(store: Store<WorkbenchStore>, payload: GitRefreshPayload) {
        Self::apply_git_state(
            store,
            payload.is_repo,
            payload.branch,
            payload.branches,
            payload.summary,
            payload.truncated,
            payload.entries,
            payload.files,
            payload.staged_truncated,
            payload.staged_files,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_git_state(
        store: Store<WorkbenchStore>,
        is_repo: bool,
        branch: String,
        branches: Vec<String>,
        summary: String,
        truncated: bool,
        entries: Vec<GitStatusEntryRow>,
        files: Vec<DiffFileRow>,
        staged_truncated: bool,
        staged_files: Vec<DiffFileRow>,
    ) {
        if store.tools().git_is_repo().get_untracked() != is_repo {
            store.tools().git_is_repo().set(is_repo);
        }
        if store.tools().git_branch().get_untracked() != branch {
            store.tools().git_branch().set(branch);
        }
        if store.tools().git_branches().get_untracked() != branches {
            store.tools().git_branches().set(branches);
        }
        if !is_repo && store.tools().new_branch_form_open().get_untracked() {
            store.tools().new_branch_form_open().set(false);
            store.tools().draft_new_branch_name().set(String::new());
        }
        if store.tools().git_status_summary().get_untracked() != summary {
            store.tools().git_status_summary().set(summary);
        }
        if store.tools().git_diff_truncated().get_untracked() != truncated {
            store.tools().git_diff_truncated().set(truncated);
        }
        if store.tools().git_entries().get_untracked() != entries {
            store.tools().git_entries().set(entries);
        }
        if store.tools().diff_files().get_untracked() != files {
            store.tools().diff_files().set(files);
        }
        if store.tools().staged_diff_truncated().get_untracked() != staged_truncated {
            store.tools().staged_diff_truncated().set(staged_truncated);
        }
        if store.tools().staged_diff_files().get_untracked() != staged_files {
            store.tools().staged_diff_files().set(staged_files);
        }
        let preview_path = store.tools().untracked_preview_path().get_untracked();
        if !preview_path.is_empty() {
            let still_untracked = store
                .tools()
                .git_entries()
                .get_untracked()
                .iter()
                .any(|e| e.bucket == "Untracked" && e.path == preview_path);
            if !still_untracked {
                store.tools().untracked_preview_path().set(String::new());
                store.tools().untracked_preview_lines().set(Vec::new());
                store.tools().untracked_preview_binary().set(false);
                store.tools().untracked_preview_truncated().set(false);
            }
        }
    }

    fn clear_git_state(store: Store<WorkbenchStore>, summary: String) {
        Self::apply_git_state(
            store,
            false,
            String::new(),
            Vec::new(),
            summary,
            false,
            Vec::new(),
            Vec::new(),
            false,
            Vec::new(),
        );
    }

    // === M9 Files Editor CRUD ===

    pub fn mark_workspace_file_dirty(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !store
            .tools()
            .selected_file_path()
            .get_untracked()
            .is_empty()
            && !store.tools().selected_file_readonly().get_untracked()
            && !store.tools().selected_file_dirty().get_untracked()
        {
            store.tools().selected_file_dirty().set(true);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn save_workspace_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let rel_path = store.tools().selected_file_path().get_untracked();
        if rel_path.trim().is_empty() || store.tools().selected_file_readonly().get_untracked() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "未绑定项目工作区，无法保存文件",
            ))));
        };
        let content = store.tools().selected_file_content().get_untracked();
        let active_project = store.shell().active_project_id().get_untracked();
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let (result, diagnostics) = match WorkspaceSandbox::new(&root) {
                    Ok(sandbox) => match sandbox.write_atomic(&rel_path, content.as_bytes()) {
                        Ok(_) => {
                            let diags = if !active_project.is_empty() {
                                collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &rel_path, true)
                            } else {
                                None
                            };
                            (Ok(()), diags)
                        }
                        Err(err) => (Err(format!("保存文件失败 {rel_path}: {err}")), None),
                    },
                    Err(err) => (Err(err.to_string()), None),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFileSaved {
                        project_id: active_project,
                        rel_path,
                        diagnostics,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        let sandbox = WorkspaceSandbox::new(&root)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        sandbox
            .write_atomic(&rel_path, content.as_bytes())
            .map_err(|err| {
                DesktopError::Harness(HarnessError::Agent(format!(
                    "保存文件失败 {rel_path}: {err}"
                )))
            })?;
        store.tools().selected_file_dirty().set(false);
        if let Ok(project_id) = ProjectId::new(&active_project) {
            let _ = self
                .harness_read()
                .notify_project_file_saved(&project_id, &rel_path);
        }
        let _ = self.sync_git_passive(store, &active_project);
        let msg = format!("已保存文件：{rel_path}");
        self.show_toast(store, "success", msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn handle_lsp_diagnostics_updated(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        diagnostics: Vec<LspDiagnosticRow>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_project_id().get_untracked() == project_id
            && store.tools().lsp_diagnostics().get_untracked() != diagnostics
        {
            store.tools().lsp_diagnostics().set(diagnostics);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn toggle_new_file_form(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let next = !store.tools().new_file_form_open().get_untracked();
        store.tools().new_file_form_open().set(next);
        if next {
            store.tools().new_dir_form_open().set(false);
            store.tools().draft_new_dir_path().set(String::new());
            store.tools().rename_path_target().set(String::new());
            store.tools().draft_rename_path().set(String::new());
        } else {
            store.tools().draft_new_file_path().set(String::new());
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_new_dir_form(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let next = !store.tools().new_dir_form_open().get_untracked();
        store.tools().new_dir_form_open().set(next);
        if next {
            store.tools().new_file_form_open().set(false);
            store.tools().draft_new_file_path().set(String::new());
            store.tools().rename_path_target().set(String::new());
            store.tools().draft_rename_path().set(String::new());
        } else {
            store.tools().draft_new_dir_path().set(String::new());
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn start_rename_workspace_path(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let trimmed = rel_path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let store = session.store;
        store.tools().new_file_form_open().set(false);
        store.tools().draft_new_file_path().set(String::new());
        store.tools().new_dir_form_open().set(false);
        store.tools().draft_new_dir_path().set(String::new());
        store.tools().rename_path_target().set(trimmed.clone());
        store.tools().draft_rename_path().set(trimmed);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_rename_workspace_path(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.tools().rename_path_target().set(String::new());
        store.tools().draft_rename_path().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn create_workspace_dir(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.create_workspace_dir_with_ctx(window_id, cx, None)
    }

    pub(super) fn create_workspace_dir_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let raw = store.tools().draft_new_dir_path().get_untracked();
        let rel_path = raw.trim().replace('\\', "/");
        if rel_path.is_empty() || rel_path.starts_with('/') {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入合法的工作区相对目录路径",
            ))));
        }
        let project_id = self.active_project_id_parsed(store)?;
        let root = self.active_workspace_root(store)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let (result, files) = match guard.workspace_create_dir(&project_id, &rel_path) {
                    Ok(_) => {
                        let entries = root
                            .as_deref()
                            .filter(|d| d.is_dir())
                            .map(collect_workspace_files)
                            .unwrap_or_default();
                        (Ok(()), entries)
                    }
                    Err(err) => (Err(format!("创建文件夹失败: {err}")), Vec::new()),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceDirCreated {
                        project_id: project_id.as_str().to_owned(),
                        rel_path,
                        files,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        self.harness_read()
            .workspace_create_dir(&project_id, &rel_path)?;
        store.tools().draft_new_dir_path().set(String::new());
        store.tools().new_dir_form_open().set(false);
        store.tools().selected_dir_path().set(rel_path.clone());
        self.refresh_workspace_files_in_store(store)?;
        let _ = self.sync_git_passive(store, project_id.as_str());
        self.show_toast(store, "success", format!("已新建文件夹：{rel_path}"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn rename_workspace_path(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.rename_workspace_path_with_ctx(window_id, cx, None)
    }

    pub(super) fn rename_workspace_path_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let from_rel = store
            .tools()
            .rename_path_target()
            .get_untracked()
            .trim()
            .replace('\\', "/");
        let to_rel = store
            .tools()
            .draft_rename_path()
            .get_untracked()
            .trim()
            .replace('\\', "/");
        if from_rel.is_empty() || to_rel.is_empty() || to_rel.starts_with('/') {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入合法的工作区相对路径",
            ))));
        }
        if from_rel == to_rel {
            return self.cancel_rename_workspace_path(window_id, cx);
        }
        let is_dir = store
            .tools()
            .workspace_files()
            .get_untracked()
            .iter()
            .find(|e| e.path == from_rel)
            .is_some_and(|e| e.is_dir);
        let project_id = self.active_project_id_parsed(store)?;
        let root = self.active_workspace_root(store)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let (result, files) =
                    match guard.workspace_rename_path(&project_id, &from_rel, &to_rel) {
                        Ok(_) => {
                            let entries = root
                                .as_deref()
                                .filter(|d| d.is_dir())
                                .map(collect_workspace_files)
                                .unwrap_or_default();
                            (Ok(()), entries)
                        }
                        Err(err) => (Err(format!("重命名失败: {err}")), Vec::new()),
                    };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspacePathRenamed {
                        project_id: project_id.as_str().to_owned(),
                        from_rel,
                        to_rel,
                        is_dir,
                        files,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        self.harness_read()
            .workspace_rename_path(&project_id, &from_rel, &to_rel)?;
        store.tools().rename_path_target().set(String::new());
        store.tools().draft_rename_path().set(String::new());
        Self::update_paths_after_rename(store, &from_rel, &to_rel, is_dir);
        self.refresh_workspace_files_in_store(store)?;
        let _ = self.sync_git_passive(store, project_id.as_str());
        self.show_toast(store, "success", format!("已重命名：{from_rel} → {to_rel}"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_workspace_dir(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = rel_path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let project_id = self.active_project_id_parsed(store)?;
        let root = self.active_workspace_root(store)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let (result, files) = match guard.workspace_delete_dir(&project_id, &trimmed, true)
                {
                    Ok(()) => {
                        let entries = root
                            .as_deref()
                            .filter(|d| d.is_dir())
                            .map(collect_workspace_files)
                            .unwrap_or_default();
                        (Ok(()), entries)
                    }
                    Err(err) => (Err(format!("删除文件夹失败 {trimmed}: {err}")), Vec::new()),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceDirDeleted {
                        project_id: project_id.as_str().to_owned(),
                        rel_path: trimmed,
                        files,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        self.harness_read()
            .workspace_delete_dir(&project_id, &trimmed, true)?;
        Self::clear_paths_under_deleted_dir(store, &trimmed);
        self.refresh_workspace_files_in_store(store)?;
        let _ = self.sync_git_passive(store, project_id.as_str());
        self.show_toast(store, "info", format!("已删除文件夹：{trimmed}"));
        cx.flush_reactive()?;
        Ok(())
    }

    fn update_paths_after_rename(
        store: Store<WorkbenchStore>,
        from_rel: &str,
        to_rel: &str,
        is_dir: bool,
    ) {
        let selected_file = store.tools().selected_file_path().get_untracked();
        if selected_file == from_rel {
            store.tools().selected_file_path().set(to_rel.to_owned());
            let lang = crate::panels::files_view::language_for_path(to_rel)
                .unwrap_or("")
                .to_owned();
            store.tools().selected_file_language().set(lang);
        } else if is_dir && let Some(suffix) = selected_file.strip_prefix(&format!("{from_rel}/")) {
            let next_path = format!("{to_rel}/{suffix}");
            store.tools().selected_file_path().set(next_path);
        }

        let selected_dir = store.tools().selected_dir_path().get_untracked();
        if selected_dir == from_rel {
            store.tools().selected_dir_path().set(to_rel.to_owned());
        } else if is_dir && let Some(suffix) = selected_dir.strip_prefix(&format!("{from_rel}/")) {
            store
                .tools()
                .selected_dir_path()
                .set(format!("{to_rel}/{suffix}"));
        }
    }

    fn clear_paths_under_deleted_dir(store: Store<WorkbenchStore>, rel_dir: &str) {
        let prefix = format!("{rel_dir}/");
        let selected_dir = store.tools().selected_dir_path().get_untracked();
        if selected_dir == rel_dir || selected_dir.starts_with(&prefix) {
            store.tools().selected_dir_path().set(String::new());
        }
        let rename_target = store.tools().rename_path_target().get_untracked();
        if rename_target == rel_dir || rename_target.starts_with(&prefix) {
            store.tools().rename_path_target().set(String::new());
            store.tools().draft_rename_path().set(String::new());
        }
        let selected_file = store.tools().selected_file_path().get_untracked();
        if selected_file == rel_dir || selected_file.starts_with(&prefix) {
            store.tools().selected_file_path().set(String::new());
            store.tools().selected_file_content().set(String::new());
            store.tools().selected_file_dirty().set(false);
            store.tools().selected_file_readonly().set(false);
            store.tools().selected_file_truncated().set(false);
            store.tools().selected_file_language().set(String::new());
        }
    }

    pub fn toggle_new_branch_form(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let next = !store.tools().new_branch_form_open().get_untracked();
        store.tools().new_branch_form_open().set(next);
        if !next {
            store.tools().draft_new_branch_name().set(String::new());
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_checkout_branch(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        branch: &str,
        create: bool,
    ) -> Result<(), DesktopError> {
        self.git_checkout_branch_with_ctx(window_id, cx, None, branch, create)
    }

    pub(super) fn git_checkout_branch_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        branch: &str,
        create: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = branch.trim().to_owned();
        if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入合法的分支名称（不能包含空格）",
            ))));
        }
        let project_id = self.active_project_id_parsed(store)?;
        let root = self.active_workspace_root(store)?;
        let open_clean_path = (!store.tools().selected_file_dirty().get_untracked())
            .then(|| store.tools().selected_file_path().get_untracked())
            .filter(|p| !p.trim().is_empty());
        let toast_msg = if create {
            format!("已创建并切换到分支：{trimmed}")
        } else {
            format!("已切换到分支：{trimmed}")
        };

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            let lsp_manager = self.harness_read().lsp_manager();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                match guard.workspace_git_checkout_branch(&project_id, &trimmed, create) {
                    Ok(_) => {
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitActionCompleted {
                                project_id: project_id.as_str().to_owned(),
                                toast_tone: "success",
                                toast_msg,
                                git,
                            }
                            .into(),
                        );
                        if let Some(dir) = root.filter(|d| d.is_dir()) {
                            let files = collect_workspace_files(&dir);
                            dispatch_ctx.dispatch(
                                CodingMsg::WorkspaceFilesLoaded {
                                    project_id: project_id.as_str().to_owned(),
                                    files,
                                }
                                .into(),
                            );
                            if let Some(rel_path) = open_clean_path
                                && let Ok((content, truncated, readonly, language)) =
                                    read_workspace_file_payload(&dir, &rel_path)
                            {
                                let diagnostics = if !readonly {
                                    WorkspaceSandbox::new(&dir).ok().and_then(|sandbox| {
                                        collect_lsp_diagnostic_rows(
                                            &lsp_manager,
                                            &sandbox,
                                            &rel_path,
                                            false,
                                        )
                                    })
                                } else {
                                    None
                                };
                                dispatch_ctx.dispatch(
                                    CodingMsg::WorkspaceFileAutoReloaded {
                                        project_id: project_id.as_str().to_owned(),
                                        rel_path,
                                        content,
                                        truncated,
                                        readonly,
                                        language,
                                        diagnostics,
                                    }
                                    .into(),
                                );
                            }
                        }
                    }
                    Err(err) => {
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitActionCompleted {
                                project_id: project_id.as_str().to_owned(),
                                toast_tone: "error",
                                toast_msg: err.to_string(),
                                git,
                            }
                            .into(),
                        );
                    }
                }
            });
            return Ok(());
        }

        self.harness_read()
            .workspace_git_checkout_branch(&project_id, &trimmed, create)?;
        if create {
            store.tools().draft_new_branch_name().set(String::new());
            store.tools().new_branch_form_open().set(false);
        }
        self.sync_git_passive(store, project_id.as_str())?;
        self.refresh_workspace_files_in_store(store)?;
        self.show_toast(store, "success", toast_msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn create_workspace_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.create_workspace_file_with_ctx(window_id, cx, None)
    }

    pub(super) fn create_workspace_file_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let raw = store.tools().draft_new_file_path().get_untracked();
        let rel_path = raw.trim().replace('\\', "/");
        if rel_path.is_empty() || rel_path.starts_with('/') {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入合法的工作区相对文件路径",
            ))));
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先打开一个本地项目工作区",
            ))));
        };
        let active_project = store.shell().active_project_id().get_untracked();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let (result, files) = match WorkspaceSandbox::new(&root) {
                    Ok(sandbox) => {
                        if sandbox.resolve_existing(&rel_path).is_ok() {
                            (Err(format!("文件已存在：{rel_path}")), Vec::new())
                        } else if sandbox.resolve_for_write(&rel_path).is_err() {
                            (
                                Err(String::from("请输入合法的工作区相对文件路径")),
                                Vec::new(),
                            )
                        } else {
                            match sandbox.write_atomic(&rel_path, b"") {
                                Ok(_) => (Ok(()), collect_workspace_files(&root)),
                                Err(err) => (Err(format!("创建文件失败: {err}")), Vec::new()),
                            }
                        }
                    }
                    Err(err) => (Err(err.to_string()), Vec::new()),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFileCreated {
                        project_id: active_project,
                        rel_path,
                        files,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        let sandbox = WorkspaceSandbox::new(&root)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        if sandbox.resolve_existing(&rel_path).is_ok() {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "文件已存在：{rel_path}"
            ))));
        }
        if sandbox.resolve_for_write(&rel_path).is_err() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入合法的工作区相对文件路径",
            ))));
        }
        sandbox.write_atomic(&rel_path, b"").map_err(|err| {
            DesktopError::Harness(HarnessError::Agent(format!("创建文件失败: {err}")))
        })?;
        store.tools().draft_new_file_path().set(String::new());
        store.tools().new_file_form_open().set(false);
        self.refresh_workspace_files_in_store(store)?;
        let _ = self.sync_git_passive(store, &active_project);
        self.select_workspace_file(window_id, cx, &rel_path)?;
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            self.show_toast(store, "success", format!("已新建文件：{rel_path}"));
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_workspace_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = rel_path.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "未绑定项目工作区",
            ))));
        };
        let active_project = store.shell().active_project_id().get_untracked();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            std::thread::spawn(move || {
                let (result, files) = match WorkspaceSandbox::new(&root)
                    .ok()
                    .and_then(|sb| sb.resolve_existing(&trimmed).ok())
                {
                    Some(target) => {
                        if target.is_dir() {
                            (Err(String::from("暂仅支持删除单个文件")), Vec::new())
                        } else {
                            match std::fs::remove_file(&target) {
                                Ok(_) => (Ok(()), collect_workspace_files(&root)),
                                Err(err) => {
                                    (Err(format!("删除文件失败 {trimmed}: {err}")), Vec::new())
                                }
                            }
                        }
                    }
                    None => (
                        Err(format!("不允许删除工作区外路径: {trimmed}")),
                        Vec::new(),
                    ),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFileDeleted {
                        project_id: active_project,
                        rel_path: trimmed,
                        files,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        let Ok(sandbox) = WorkspaceSandbox::new(&root) else {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "不允许删除工作区外路径: {trimmed}"
            ))));
        };
        let Ok(target) = sandbox.resolve_existing(&trimmed) else {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "不允许删除工作区外路径: {trimmed}"
            ))));
        };
        if target.is_dir() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "暂仅支持删除单个文件",
            ))));
        }
        std::fs::remove_file(&target).map_err(|err| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "删除文件失败 {trimmed}: {err}"
            )))
        })?;
        if store.tools().selected_file_path().get_untracked() == trimmed {
            store.tools().selected_file_path().set(String::new());
            store.tools().selected_file_content().set(String::new());
            store.tools().selected_file_dirty().set(false);
            store.tools().selected_file_readonly().set(false);
            store.tools().selected_file_truncated().set(false);
            store.tools().selected_file_language().set(String::new());
        }
        self.refresh_workspace_files_in_store(store)?;
        let _ = self.sync_git_passive(store, &active_project);
        let msg = format!("已删除文件：{trimmed}");
        self.show_toast(store, "info", msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn set_diff_view_staged(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        staged: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.tools().diff_view_staged().set(staged);
        self.refresh_diff_with_ctx(window_id, cx, None)?;
        cx.flush_reactive()?;
        Ok(())
    }

    fn run_git_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        toast_tone: &'static str,
        toast_msg: String,
        action: impl FnOnce(&LiliaHarnessRuntime, &ProjectId) -> Result<(), HarnessError>
        + Send
        + 'static,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_project_id_parsed(store)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                match action(&guard, &project_id) {
                    Ok(()) => {
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitActionCompleted {
                                project_id: project_id.as_str().to_owned(),
                                toast_tone,
                                toast_msg,
                                git,
                            }
                            .into(),
                        );
                    }
                    Err(err) => {
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitActionCompleted {
                                project_id: project_id.as_str().to_owned(),
                                toast_tone: "error",
                                toast_msg: err.to_string(),
                                git,
                            }
                            .into(),
                        );
                    }
                }
            });
            return Ok(());
        }
        {
            let guard = self.harness_read();
            action(&guard, &project_id)?;
        }
        self.sync_git_passive(store, project_id.as_str())?;
        self.show_toast(store, toast_tone, toast_msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_stage_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
    ) -> Result<(), DesktopError> {
        self.git_stage_file_with_ctx(window_id, cx, None, path)
    }

    pub(super) fn git_stage_file_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
    ) -> Result<(), DesktopError> {
        let path_owned = path.to_owned();
        let msg = format!("已暂存文件：{path}");
        self.run_git_action(window_id, cx, context, "success", msg, move |h, pid| {
            h.workspace_git_stage_file(pid, &path_owned).map(|_| ())
        })
    }

    pub fn git_unstage_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
    ) -> Result<(), DesktopError> {
        self.git_unstage_file_with_ctx(window_id, cx, None, path)
    }

    pub(super) fn git_unstage_file_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
    ) -> Result<(), DesktopError> {
        let path_owned = path.to_owned();
        let msg = format!("已取消暂存：{path}");
        self.run_git_action(window_id, cx, context, "info", msg, move |h, pid| {
            h.workspace_git_unstage_file(pid, &path_owned).map(|_| ())
        })
    }

    pub fn git_discard_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_project_id_parsed(store)?;
        let path_owned = path.to_owned();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let root = self.active_workspace_root(store)?;
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                match guard.workspace_git_discard_file(&project_id, &path_owned) {
                    Ok(_) => {
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitActionCompleted {
                                project_id: project_id.as_str().to_owned(),
                                toast_tone: "info",
                                toast_msg: format!("已放弃更改：{path_owned}"),
                                git,
                            }
                            .into(),
                        );
                        if let Some(dir) = root.filter(|d| d.is_dir()) {
                            dispatch_ctx.dispatch(
                                CodingMsg::WorkspaceFilesLoaded {
                                    project_id: project_id.as_str().to_owned(),
                                    files: collect_workspace_files(&dir),
                                }
                                .into(),
                            );
                        }
                    }
                    Err(err) => {
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitActionCompleted {
                                project_id: project_id.as_str().to_owned(),
                                toast_tone: "error",
                                toast_msg: err.to_string(),
                                git,
                            }
                            .into(),
                        );
                    }
                }
            });
            return Ok(());
        }
        self.harness_read()
            .workspace_git_discard_file(&project_id, path)?;
        self.sync_git_passive(store, project_id.as_str())?;
        self.refresh_workspace_files_in_store(store)?;
        self.show_toast(store, "info", format!("已放弃更改：{path}"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_stage_hunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        self.git_stage_hunk_with_ctx(window_id, cx, None, path, hunk_index)
    }

    pub(super) fn git_stage_hunk_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        let path_owned = path.to_owned();
        let msg = format!("已暂存 {path} 变更块 #{}", hunk_index + 1);
        self.run_git_action(window_id, cx, context, "success", msg, move |h, pid| {
            h.workspace_git_stage_hunk(pid, &path_owned, hunk_index)
                .map(|_| ())
        })
    }

    pub fn git_unstage_hunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        self.git_unstage_hunk_with_ctx(window_id, cx, None, path, hunk_index)
    }

    pub(super) fn git_unstage_hunk_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        let path_owned = path.to_owned();
        let msg = format!("已取消暂存 {path} 变更块 #{}", hunk_index + 1);
        self.run_git_action(window_id, cx, context, "info", msg, move |h, pid| {
            h.workspace_git_unstage_hunk(pid, &path_owned, hunk_index)
                .map(|_| ())
        })
    }

    pub fn git_revert_hunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        let path_owned = path.to_owned();
        let msg = format!("已还原 {path} 变更块 #{}", hunk_index + 1);
        self.run_git_action(window_id, cx, None, "info", msg, move |h, pid| {
            h.workspace_git_revert_hunk(pid, &path_owned, hunk_index)
                .map(|_| ())
        })
    }

    pub fn git_stage_all_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.run_git_action(
            window_id,
            cx,
            context,
            "success",
            String::from("已暂存全部更改"),
            move |h, pid| h.workspace_git_stage_all(pid).map(|_| ()),
        )
    }

    pub fn git_unstage_all_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.run_git_action(
            window_id,
            cx,
            context,
            "info",
            String::from("已取消暂存全部更改"),
            move |h, pid| h.workspace_git_unstage_all(pid).map(|_| ()),
        )
    }

    pub fn load_untracked_diff_preview_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = rel_path.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let active_project = store.shell().active_project_id().get_untracked();
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let (lines, is_binary, truncated) = read_untracked_preview_lines(&root, &trimmed);
                dispatch_ctx.dispatch(
                    CodingMsg::UntrackedDiffPreviewLoaded {
                        project_id: active_project,
                        rel_path: trimmed,
                        lines,
                        is_binary,
                        truncated,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let (lines, is_binary, truncated) = read_untracked_preview_lines(&root, &trimmed);
        store.tools().untracked_preview_path().set(trimmed);
        store.tools().untracked_preview_lines().set(lines);
        store.tools().untracked_preview_binary().set(is_binary);
        store.tools().untracked_preview_truncated().set(truncated);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_commit_changes(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.git_commit_changes_with_ctx(window_id, cx, None)
    }

    pub(super) fn git_commit_changes_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let message = store.tools().draft_commit_message().get_untracked();
        if message.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入提交说明",
            ))));
        }
        let project_id = self.active_project_id_parsed(store)?;
        let trimmed_msg = message.trim().to_owned();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                match guard.workspace_git_commit(&project_id, &trimmed_msg) {
                    Ok(committed) => {
                        let short_hash: String = committed.commit_hash.chars().take(8).collect();
                        let note = format!("提交成功 ({short_hash})：{}", committed.summary);
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitCommitCompleted {
                                project_id: project_id.as_str().to_owned(),
                                committed: true,
                                toast_tone: "success",
                                toast_msg: note,
                                git,
                            }
                            .into(),
                        );
                    }
                    Err(err) => {
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitCommitCompleted {
                                project_id: project_id.as_str().to_owned(),
                                committed: false,
                                toast_tone: "error",
                                toast_msg: err.to_string(),
                                git,
                            }
                            .into(),
                        );
                    }
                }
            });
            return Ok(());
        }
        let committed = self
            .harness_read()
            .workspace_git_commit(&project_id, &trimmed_msg)?;
        store.tools().draft_commit_message().set(String::new());
        self.sync_git_passive(store, project_id.as_str())?;
        let short_hash: String = committed.commit_hash.chars().take(8).collect();
        let note = format!("提交成功 ({short_hash})：{}", committed.summary);
        self.show_toast(store, "success", note);
        cx.flush_reactive()?;
        Ok(())
    }
}

pub(super) fn project_workspace_root(project: &Project) -> Option<PathBuf> {
    project
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            project
                .git_workspace
                .as_ref()
                .and_then(|git| git.worktree_path.as_deref().or(git.repository.as_deref()))
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
}

pub(super) const MAX_WORKSPACE_FILE_ENTRIES: usize = 800;

pub(super) fn collect_workspace_files(root: &Path) -> Vec<WorkspaceFileEntryRow> {
    collect_workspace_files_with_truncated(root).0
}

pub(super) fn collect_workspace_files_with_truncated(
    root: &Path,
) -> (Vec<WorkspaceFileEntryRow>, bool) {
    const MAX_DEPTH: usize = 6;
    const SKIP_DIRS: [&str; 8] = [
        ".git",
        "target",
        "node_modules",
        "dist",
        "build",
        ".next",
        ".venv",
        "__pycache__",
    ];

    fn walk_dir(
        dir: &Path,
        parent_rel: &str,
        depth: usize,
        out: &mut Vec<WorkspaceFileEntryRow>,
        truncated: &mut bool,
    ) {
        if depth > MAX_DEPTH {
            return;
        }
        if out.len() >= MAX_WORKSPACE_FILE_ENTRIES {
            *truncated = true;
            return;
        }
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return;
        };
        let mut children: Vec<(bool, String, PathBuf)> = read_dir
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let file_type = entry.file_type().ok()?;
                if file_type.is_symlink() {
                    return None;
                }
                let is_dir = file_type.is_dir();
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_dir && SKIP_DIRS.contains(&name.as_str()) {
                    return None;
                }
                Some((is_dir, name, entry.path()))
            })
            .collect();

        children.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
                .then_with(|| a.1.cmp(&b.1))
        });

        for (is_dir, name, child_path) in children {
            if out.len() >= MAX_WORKSPACE_FILE_ENTRIES {
                *truncated = true;
                break;
            }
            let rel_path = if parent_rel.is_empty() {
                name.clone()
            } else {
                format!("{parent_rel}/{name}")
            };
            out.push(WorkspaceFileEntryRow {
                path: rel_path.clone(),
                name,
                parent_path: parent_rel.to_owned(),
                is_dir,
                depth,
            });
            if is_dir && depth < MAX_DEPTH {
                walk_dir(&child_path, &rel_path, depth + 1, out, truncated);
            }
        }
    }

    let mut entries = Vec::new();
    let mut truncated = false;
    walk_dir(root, "", 0, &mut entries, &mut truncated);
    (entries, truncated)
}

pub(super) fn compute_git_refresh_payload(
    harness: &LiliaHarnessRuntime,
    project_id: &ProjectId,
) -> Result<GitRefreshPayload, String> {
    let snapshot = harness
        .workspace_git_status(project_id)
        .map_err(|err| err.to_string())?;
    let diff = harness
        .workspace_git_diff_unstaged(project_id)
        .map_err(|err| err.to_string())?;
    let summary = git_status_summary_text(&snapshot);
    let branch = snapshot.branch.clone().unwrap_or_default();
    let branches = if snapshot.is_git_repo {
        harness
            .workspace_git_list_branches(project_id)
            .map(|list| list.into_iter().map(|info| info.name).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let (entries, entries_capped) = git_status_entries_from_snapshot_with_truncated(&snapshot);
    let (files, unstaged_capped) = diff_file_rows_from_result_with_truncated(&diff);
    let (staged_files, staged_truncated) = harness
        .workspace_git_diff_staged(project_id)
        .map(|d| {
            let (rows, capped) = diff_file_rows_from_result_with_truncated(&d);
            (rows, d.truncated || capped)
        })
        .unwrap_or_default();
    Ok(GitRefreshPayload {
        is_repo: snapshot.is_git_repo,
        branch,
        branches,
        summary,
        truncated: diff.truncated || unstaged_capped || entries_capped,
        entries,
        files,
        staged_truncated,
        staged_files,
    })
}

fn read_untracked_preview_lines(root: &Path, rel_path: &str) -> (Vec<String>, bool, bool) {
    const MAX_PREVIEW_BYTES: usize = 64 * 1024;
    const MAX_PREVIEW_LINES: usize = 200;

    let Ok(sandbox) = WorkspaceSandbox::new(root) else {
        return (Vec::new(), false, false);
    };
    let Ok(target) = sandbox.resolve_existing(rel_path) else {
        return (Vec::new(), false, false);
    };
    if !target.is_file() {
        return (Vec::new(), false, false);
    }
    let Ok(file) = std::fs::File::open(&target) else {
        return (Vec::new(), false, false);
    };
    let mut buf = Vec::with_capacity(MAX_PREVIEW_BYTES.min(8192));
    if file
        .take((MAX_PREVIEW_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return (Vec::new(), false, false);
    }
    let bytes_truncated = buf.len() > MAX_PREVIEW_BYTES;
    if bytes_truncated {
        buf.truncate(MAX_PREVIEW_BYTES);
    }
    if buf.contains(&0) {
        return (Vec::new(), true, false);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = Vec::new();
    let mut lines_truncated = false;
    for line in text.lines() {
        if lines.len() >= MAX_PREVIEW_LINES {
            lines_truncated = true;
            break;
        }
        lines.push(line.to_owned());
    }
    (lines, false, bytes_truncated || lines_truncated)
}

fn read_workspace_file_payload(
    root: &Path,
    trimmed: &str,
) -> Result<(String, bool, bool, String), String> {
    const MAX_FILE_EDIT_BYTES: usize = 512 * 1024;

    let sandbox =
        WorkspaceSandbox::new(root).map_err(|_| format!("不允许访问工作区外路径: {trimmed}"))?;
    let target = sandbox
        .resolve_existing(trimmed)
        .map_err(|_| format!("不允许访问工作区外路径: {trimmed}"))?;
    if target.is_dir() {
        return Ok((String::new(), false, true, String::new()));
    }
    let file =
        std::fs::File::open(&target).map_err(|err| format!("无法读取文件 {trimmed}: {err}"))?;
    let mut buf = Vec::with_capacity(MAX_FILE_EDIT_BYTES.min(8192));
    file.take((MAX_FILE_EDIT_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| format!("读取文件失败 {trimmed}: {err}"))?;
    let truncated = buf.len() > MAX_FILE_EDIT_BYTES;
    if truncated {
        buf.truncate(MAX_FILE_EDIT_BYTES);
    }
    let is_binary = buf.contains(&0);
    let content = if is_binary {
        String::from("[二进制文件，不支持文本编辑]")
    } else {
        String::from_utf8_lossy(&buf).into_owned()
    };
    let lang = crate::panels::files_view::language_for_path(trimmed)
        .unwrap_or("")
        .to_owned();
    Ok((content, truncated, is_binary || truncated, lang))
}

fn collect_lsp_diagnostic_rows(
    lsp_manager: &lilia_harness::LspManager,
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
    notify_saved: bool,
) -> Option<Vec<LspDiagnosticRow>> {
    if notify_saved {
        let _ = lsp_manager.notify_document_saved(sandbox, rel_path);
    }
    if lsp_manager.diagnostics(sandbox, Some(rel_path)).is_err() {
        return None;
    }
    let mut files = lsp_manager.diagnostics(sandbox, None).ok()?;
    let norm_rel = rel_path.trim().replace('\\', "/");
    files.sort_by_key(|f| {
        let p = f
            .path
            .as_deref()
            .unwrap_or(&f.uri)
            .trim()
            .replace('\\', "/");
        !p.ends_with(&norm_rel)
    });
    let mut rows = Vec::new();
    for file in files {
        let path_label = file.path.unwrap_or_else(|| file.uri.clone());
        for diag in file.diagnostics {
            let severity = match diag.severity {
                Some(1) => String::from("错误"),
                Some(2) => String::from("警告"),
                Some(3) => String::from("提示"),
                _ => String::from("建议"),
            };
            rows.push(LspDiagnosticRow {
                path: path_label.clone(),
                line: diag.range.start.line.saturating_add(1),
                character: diag.range.start.character.saturating_add(1),
                severity,
                message: diag.message,
            });
            if rows.len() >= 200 {
                return Some(rows);
            }
        }
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untracked_preview_handles_text_truncation_and_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let small = dir.path().join("notes.txt");
        std::fs::write(&small, "hello\nworld\n").expect("write small");
        let (lines, is_binary, truncated) = read_untracked_preview_lines(dir.path(), "notes.txt");
        assert!(!is_binary);
        assert!(!truncated);
        assert_eq!(lines, vec!["hello", "world"]);

        let long_text: String = (1..=250).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.path().join("long.txt"), long_text).expect("write long");
        let (lines, is_binary, truncated) = read_untracked_preview_lines(dir.path(), "long.txt");
        assert!(!is_binary);
        assert!(truncated);
        assert_eq!(lines.len(), 200);

        std::fs::write(dir.path().join("bin.dat"), b"\x00\x01\x02hello").expect("write bin");
        let (lines, is_binary, truncated) = read_untracked_preview_lines(dir.path(), "bin.dat");
        assert!(is_binary);
        assert!(!truncated);
        assert!(lines.is_empty());
    }

    #[test]
    fn collect_workspace_files_includes_nested_dirs_and_renamed_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        sandbox.create_dir("src/utils").expect("create dir");
        sandbox
            .write_atomic("src/utils/mod.rs", b"pub fn ok() {}\n")
            .expect("write file");

        let before = collect_workspace_files(dir.path());
        assert!(before.iter().any(|e| e.path == "src/utils" && e.is_dir));
        assert!(
            before
                .iter()
                .any(|e| e.path == "src/utils/mod.rs" && !e.is_dir)
        );

        sandbox
            .rename_path("src/utils/mod.rs", "src/utils/helpers.rs")
            .expect("rename file");
        let after_rename = collect_workspace_files(dir.path());
        assert!(!after_rename.iter().any(|e| e.path == "src/utils/mod.rs"));
        assert!(
            after_rename
                .iter()
                .any(|e| e.path == "src/utils/helpers.rs" && !e.is_dir)
        );

        sandbox
            .delete_dir("src/utils", true)
            .expect("delete dir recursively");
        let after_delete = collect_workspace_files(dir.path());
        assert!(!after_delete.iter().any(|e| e.path.starts_with("src/utils")));
    }

    #[test]
    fn git_refresh_payload_lists_branches_and_tracks_branch_creation() {
        let home = tempfile::tempdir().expect("home tempdir");
        let repo = tempfile::tempdir().expect("repo tempdir");
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .env("GIT_TERMINAL_PROMPT", "0")
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "test@lilia.dev"]);
        run_git(&["config", "user.name", "Lilia Test"]);
        std::fs::write(repo.path().join("README.md"), "# Lilia\n").expect("write readme");
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-m", "init"]);

        let runtime = LiliaHarnessRuntime::open_in_dir(home.path(), lilia_harness::LiliaMode::Code)
            .expect("open harness runtime");
        let project = runtime
            .create_project(
                "git-branch-test",
                Some(repo.path().to_string_lossy().as_ref()),
            )
            .expect("create project");

        let before = compute_git_refresh_payload(&runtime, &project.id).expect("initial refresh");
        assert!(before.is_repo);
        assert!(!before.branch.is_empty());
        assert!(before.branches.contains(&before.branch));

        runtime
            .workspace_git_checkout_branch(&project.id, "feat/p2-branch-switcher", true)
            .expect("create and checkout branch");
        let after = compute_git_refresh_payload(&runtime, &project.id).expect("after checkout");
        assert_eq!(after.branch, "feat/p2-branch-switcher");
        assert!(
            after
                .branches
                .iter()
                .any(|b| b == "feat/p2-branch-switcher")
        );
        assert!(after.branches.iter().any(|b| b == &before.branch));
    }
}
