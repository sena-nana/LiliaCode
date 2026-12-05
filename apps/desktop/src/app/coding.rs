use std::io::Read;
use std::path::{Path, PathBuf};

use lilia_harness::{HarnessError, LiliaHarnessRuntime, Project, ProjectId, WorkspaceSandbox};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::messages::{CodingMsg, DesktopMessage, GitRefreshPayload};
use crate::store::{
    DiffFileRow, GitStatusEntryRow, LspDiagnosticRow, ShellStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkspaceFileEntryRow,
    diff_file_rows_from_result, git_status_entries_from_snapshot, git_status_summary_text,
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
            CodingMsg::GitCommitChanges => {
                self.git_commit_changes_with_ctx(window_id, cx, context)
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
                if store.shell().active_project_id().get_untracked() == project_id
                    && store.tools().workspace_files().get_untracked() != files
                {
                    store.tools().workspace_files().set(files);
                }
                cx.flush_reactive()?;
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
                            self.select_workspace_file_with_ctx(
                                window_id,
                                cx,
                                context,
                                &rel_path,
                            )?;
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
                dispatch_ctx.dispatch(
                    CodingMsg::GitStateRefreshed {
                        project_id,
                        result,
                    }
                    .into(),
                );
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let root = self.active_workspace_root(store)?;
            std::thread::spawn(move || {
                let files = match root {
                    Some(dir) if dir.is_dir() => collect_workspace_files(&dir),
                    _ => Vec::new(),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFilesLoaded {
                        project_id: active_project,
                        files,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        self.refresh_workspace_files_in_store(store)?;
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

    pub(super) fn select_workspace_file_with_ctx(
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
        let active_project = store.shell().active_project_id().get_untracked();
        let trimmed = rel_path.trim().to_owned();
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

        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                match read_workspace_file_payload(&root, &trimmed) {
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
        let entries = match root {
            Some(dir) if dir.is_dir() => collect_workspace_files(&dir),
            _ => Vec::new(),
        };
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
            Self::clear_git_state(
                store,
                String::from("请选择包含工作区的项目以查看 Git 状态"),
            );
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
    }

    fn clear_git_state(store: Store<WorkbenchStore>, summary: String) {
        Self::apply_git_state(
            store,
            false,
            String::new(),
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
        if !store.tools().selected_file_path().get_untracked().is_empty()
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
        if !next {
            store.tools().draft_new_file_path().set(String::new());
        }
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
                    None => (Err(format!("不允许删除工作区外路径: {trimmed}")), Vec::new()),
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
        action: impl FnOnce(&LiliaHarnessRuntime, &ProjectId) -> Result<(), HarnessError> + Send + 'static,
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
            store.tools().draft_commit_message().set(String::new());
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                match guard.workspace_git_commit(&project_id, &trimmed_msg) {
                    Ok(committed) => {
                        let short_hash: String = committed.commit_hash.chars().take(8).collect();
                        let note = format!("提交成功 ({short_hash})：{}", committed.summary);
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitActionCompleted {
                                project_id: project_id.as_str().to_owned(),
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
            cx.flush_reactive()?;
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

pub(super) fn collect_workspace_files(root: &Path) -> Vec<WorkspaceFileEntryRow> {
    const MAX_DEPTH: usize = 4;
    const MAX_ENTRIES: usize = 300;
    const SKIP_DIRS: [&str; 6] = [".git", "target", "node_modules", "dist", "build", ".next"];

    fn walk_dir(dir: &Path, parent_rel: &str, depth: usize, out: &mut Vec<WorkspaceFileEntryRow>) {
        if depth > MAX_DEPTH || out.len() >= MAX_ENTRIES {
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
            if out.len() >= MAX_ENTRIES {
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
                walk_dir(&child_path, &rel_path, depth + 1, out);
            }
        }
    }

    let mut entries = Vec::new();
    walk_dir(root, "", 0, &mut entries);
    entries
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
    let entries = git_status_entries_from_snapshot(&snapshot);
    let files = diff_file_rows_from_result(&diff);
    let (staged_files, staged_truncated) = harness
        .workspace_git_diff_staged(project_id)
        .map(|d| (diff_file_rows_from_result(&d), d.truncated))
        .unwrap_or_default();
    Ok(GitRefreshPayload {
        is_repo: snapshot.is_git_repo,
        branch,
        summary,
        truncated: diff.truncated,
        entries,
        files,
        staged_truncated,
        staged_files,
    })
}

fn read_workspace_file_payload(
    root: &Path,
    trimmed: &str,
) -> Result<(String, bool, bool, String), String> {
    const MAX_FILE_EDIT_BYTES: usize = 512 * 1024;

    let sandbox = WorkspaceSandbox::new(root)
        .map_err(|_| format!("不允许访问工作区外路径: {trimmed}"))?;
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
