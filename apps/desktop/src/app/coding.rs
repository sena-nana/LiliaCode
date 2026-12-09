use std::io::Read;
use std::path::{Path, PathBuf};

use lilia_harness::{
    GitConflictSide, GitDiffResult, HarnessError, LiliaHarnessRuntime, Project, ProjectId,
    SubagentNode, TaskId, WorkspaceSandbox, WorkspaceSearchOptions,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::messages::{CodingMsg, DesktopMessage, GitRefreshPayload, ShellMsg};
use crate::store::{
    DiffFileRow, FileOutlineRow, GitBranchDetailRow, GitConflictEntryRow, GitLogEntryRow,
    GitRemoteBranchRow, GitStashEntryRow, GitStatusEntryRow, GitWorktreeRow,
    LspCompletionOptionRow, LspDiagnosticRow, LspLocationRow, OpenFileTab, ShellStoreStoreFields,
    StashedProjectTabs, ToolsStoreStoreFields, WORKSPACE_SEARCH_MAX_FILE_BYTES,
    WORKSPACE_SEARCH_PAGE_SIZE, WorkbenchStore, WorkbenchStoreStoreFields, WorkspaceFileEntryRow,
    WorkspaceSearchHitRow, diff_file_rows_from_result_with_truncated,
    extract_subagent_role_from_summary, git_detailed_status_entries_from_snapshot_with_truncated,
    git_detailed_status_summary_text, parse_unified_diff_to_rows, trajectory_rows_from_view,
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
                            let mut files = files;
                            ensure_dir_in_workspace_entries(&mut files, &rel_path);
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
                    if subtab == "subagents" {
                        self.sync_subagents_live_state_from_store(session.store);
                    }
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
                self.toggle_subagent_transcript(window_id, cx, &sub_id)?;
                if let Some(session) = self.windows.get(&window_id) {
                    self.sync_subagents_live_state_from_store(session.store);
                    cx.flush_reactive()?;
                }
                Ok(())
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
                if store.shell().active_project_id().get_untracked() == project_id {
                    let (mtime_nanos, content_hash) =
                        self.read_workspace_file_mtime_and_hash(store, &rel_path);
                    let mut tabs = store.tools().open_files().get_untracked();
                    if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
                        if !tab.dirty {
                            tab.content = content.clone();
                            tab.truncated = truncated;
                            tab.readonly = readonly;
                            tab.language = language.clone();
                            tab.disk_mtime_nanos = mtime_nanos;
                            tab.disk_hash = content_hash;
                            tab.conflict_detected = false;
                        } else if content_hash != 0 && content_hash != tab.disk_hash {
                            tab.conflict_detected = true;
                            tab.conflict_disk_content = content.clone();
                            tab.conflict_disk_mtime_nanos = mtime_nanos;
                            tab.conflict_disk_hash = content_hash;
                        }
                        store.tools().open_files().set(tabs);
                    }
                    if store.tools().selected_file_path().get_untracked() == rel_path {
                        if !store.tools().selected_file_dirty().get_untracked() {
                            if store.tools().selected_file_content().get_untracked() != content {
                                store.tools().selected_file_content().set(content);
                            }
                            store.tools().selected_file_truncated().set(truncated);
                            store.tools().selected_file_readonly().set(readonly);
                            store.tools().selected_file_language().set(language);
                            store.tools().selected_file_disk_conflict().set(false);
                        } else if content_hash != 0 {
                            let is_conflict = store
                                .tools()
                                .open_files()
                                .get_untracked()
                                .iter()
                                .find(|t| t.path == rel_path)
                                .is_some_and(|t| t.conflict_detected);
                            if is_conflict {
                                store.tools().selected_file_disk_conflict().set(true);
                            }
                        }
                    }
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
                    Self::sync_active_tab_into_open_files(store);
                    let (mtime_nanos, content_hash) =
                        self.read_workspace_file_mtime_and_hash(store, &rel_path);
                    let mut tabs = store.tools().open_files().get_untracked();
                    if let Some(existing) = tabs.iter_mut().find(|t| t.path == rel_path) {
                        if !existing.dirty {
                            existing.content = content.clone();
                            existing.truncated = truncated;
                            existing.readonly = readonly;
                            existing.language = language.clone();
                            existing.disk_mtime_nanos = mtime_nanos;
                            existing.disk_hash = content_hash;
                            existing.conflict_detected = false;
                        }
                    } else {
                        tabs.push(OpenFileTab {
                            path: rel_path.clone(),
                            content: content.clone(),
                            language: language.clone(),
                            truncated,
                            readonly,
                            dirty: false,
                            is_image: false,
                            image_slot: String::new(),
                            image_size: None,
                            disk_mtime_nanos: mtime_nanos,
                            disk_hash: content_hash,
                            conflict_detected: false,
                            conflict_disk_content: String::new(),
                            conflict_disk_mtime_nanos: 0,
                            conflict_disk_hash: 0,
                        });
                    }
                    let outline = if readonly {
                        Vec::new()
                    } else {
                        compute_file_outline_rows(&rel_path, &content)
                    };
                    store.tools().open_files().set(tabs);
                    store
                        .tools()
                        .open_files_project_id()
                        .set(project_id.clone());
                    store.tools().selected_file_path().set(rel_path);
                    store.tools().selected_file_content().set(content);
                    store.tools().selected_file_truncated().set(truncated);
                    store.tools().selected_file_dirty().set(false);
                    store.tools().selected_file_readonly().set(readonly);
                    store.tools().selected_file_language().set(language);
                    store.tools().selected_file_outline().set(outline);
                    store.tools().lsp_completions_path().set(String::new());
                    store.tools().lsp_completions().set(Vec::new());
                    store.tools().selected_file_is_image().set(false);
                    store.tools().selected_file_image_slot().set(String::new());
                    store.tools().selected_file_image_size().set(None);
                    store.tools().selected_file_disk_conflict().set(false);
                    store.tools().lsp_hover_location().set(String::new());
                    store.tools().lsp_hover_contents().set(String::new());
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
                            let (mtime_nanos, content_hash) =
                                self.read_workspace_file_mtime_and_hash(store, &rel_path);
                            let mut tabs = store.tools().open_files().get_untracked();
                            if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
                                if store.tools().selected_file_path().get_untracked() == rel_path {
                                    tab.content =
                                        store.tools().selected_file_content().get_untracked();
                                }
                                tab.dirty = false;
                                tab.conflict_detected = false;
                                tab.conflict_disk_content.clear();
                                tab.disk_mtime_nanos = mtime_nanos;
                                tab.disk_hash = content_hash;
                                store.tools().open_files().set(tabs);
                            }
                            if store.tools().selected_file_path().get_untracked() == rel_path {
                                store.tools().selected_file_dirty().set(false);
                                store.tools().selected_file_disk_conflict().set(false);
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
                            Self::remove_tab_from_open_files(store, &rel_path);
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
                    self.auto_load_focused_untracked_preview(window_id, cx, context)?;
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
                    self.auto_load_focused_untracked_preview(window_id, cx, context)?;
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
                    store.tools().git_commit_amend().set(false);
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
            CodingMsg::SetFilesSidebarMode(mode) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .files_sidebar_mode()
                        .set(mode.to_owned());
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::SearchWorkspaceContent { query, offset } => {
                self.search_workspace_content_with_ctx(window_id, cx, context, query, offset)
            }
            CodingMsg::SearchWorkspaceContentPage(offset) => {
                let query = self
                    .windows
                    .get(&window_id)
                    .map(|s| s.store.tools().workspace_search_query().get_untracked())
                    .unwrap_or_default();
                self.search_workspace_content_with_ctx(window_id, cx, context, query, offset)
            }
            CodingMsg::WorkspaceContentSearchLoaded {
                query,
                offset,
                hits,
                has_more,
                skipped_files,
                error,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                store.tools().workspace_search_loading().set(false);
                if store.tools().workspace_search_query().get_untracked() == query {
                    store.tools().workspace_search_offset().set(offset);
                    store.tools().workspace_search_hits().set(hits);
                    store.tools().workspace_search_has_more().set(has_more);
                    store
                        .tools()
                        .workspace_search_skipped_files()
                        .set(skipped_files);
                    store
                        .tools()
                        .workspace_search_error()
                        .set(error.unwrap_or_default());
                }
                cx.flush_reactive()?;
                Ok(())
            }
            CodingMsg::OpenWorkspaceSearchHit { path, line } => {
                self.open_workspace_search_hit_with_ctx(window_id, cx, context, &path, line)
            }
            CodingMsg::SetDiffSubtab(subtab) => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                session.store.tools().diff_subtab().set(subtab.to_owned());
                cx.flush_reactive()?;
                match subtab {
                    "log" => self.refresh_git_log_with_ctx(window_id, cx, context),
                    "stashes" => self.refresh_git_stashes_with_ctx(window_id, cx, context),
                    "worktrees" => self.refresh_git_worktrees_with_ctx(window_id, cx, context),
                    "branches" => self.refresh_diff_with_ctx(window_id, cx, context),
                    _ => self.refresh_diff_with_ctx(window_id, cx, context),
                }
            }
            CodingMsg::GitFetch => {
                self.git_transfer_action_with_ctx(window_id, cx, context, "fetch")
            }
            CodingMsg::GitPull => self.git_transfer_action_with_ctx(window_id, cx, context, "pull"),
            CodingMsg::GitPush => self.git_transfer_action_with_ctx(window_id, cx, context, "push"),
            CodingMsg::GitStashPush(message) => {
                self.git_stash_push_with_ctx(window_id, cx, context, message)
            }
            CodingMsg::GitStashPop(index) => {
                self.git_stash_pop_with_ctx(window_id, cx, context, index)
            }
            CodingMsg::GitRefreshStashes => {
                self.refresh_git_stashes_with_ctx(window_id, cx, context)
            }
            CodingMsg::GitRefreshLog => self.refresh_git_log_with_ctx(window_id, cx, context),
            CodingMsg::GitRefreshWorktrees => {
                self.refresh_git_worktrees_with_ctx(window_id, cx, context)
            }
            CodingMsg::GitWorktreeAdd { path, branch } => {
                self.git_worktree_add_with_ctx(window_id, cx, context, path, branch)
            }
            CodingMsg::GitWorktreeRemove(path) => {
                self.git_worktree_remove_with_ctx(window_id, cx, context, &path)
            }
            CodingMsg::GitStashesLoaded { project_id, result } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    match result {
                        Ok(rows) => store.tools().git_stashes().set(rows),
                        Err(err) => {
                            self.show_toast(store, "error", err);
                            self.sync_window_toast(window_id, cx)?;
                        }
                    }
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::GitLogLoaded { project_id, result } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    match result {
                        Ok(rows) => store.tools().git_log_entries().set(rows),
                        Err(err) => {
                            self.show_toast(store, "error", err);
                            self.sync_window_toast(window_id, cx)?;
                        }
                    }
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::GitWorktreesLoaded { project_id, result } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    match result {
                        Ok(rows) => store.tools().git_worktrees().set(rows),
                        Err(err) => {
                            self.show_toast(store, "error", err);
                            self.sync_window_toast(window_id, cx)?;
                        }
                    }
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::InspectSubagentWorktreeDiff(subagent_id) => {
                self.inspect_subagent_worktree_diff_with_ctx(window_id, cx, context, &subagent_id)
            }
            CodingMsg::SubagentWorktreeDiffLoaded {
                subagent_id,
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(diff) => {
                        let (diff_rows, capped) = parse_unified_diff_to_rows(&diff.diff);
                        let summary_header = format!(
                            "工作树路径：{} · 暂存 {} · 未暂存 {} · 未跟踪 {}",
                            diff.worktree_path,
                            diff.staged.len(),
                            diff.unstaged.len(),
                            diff.untracked.len(),
                        );
                        store.tools().subagent_worktree_diff_id().set(subagent_id);
                        store
                            .tools()
                            .subagent_worktree_diff_title()
                            .set(summary_header);
                        store.tools().subagent_worktree_diff_text().set(diff.diff);
                        store.tools().subagent_worktree_diff_files().set(diff_rows);
                        store
                            .tools()
                            .subagent_worktree_diff_truncated()
                            .set(diff.truncated || capped);
                        store.tools().subagent_worktree_diff_open().set(false);
                    }
                    Err(err) => {
                        self.show_toast(store, "error", err);
                        self.sync_window_toast(window_id, cx)?;
                    }
                }
                cx.flush_reactive()?;
                Ok(())
            }
            CodingMsg::CloseSubagentWorktreeDiff => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .subagent_worktree_diff_open()
                        .set(false);
                    session
                        .store
                        .tools()
                        .subagent_worktree_diff_id()
                        .set(String::new());
                    session
                        .store
                        .tools()
                        .subagent_worktree_diff_files()
                        .set(Vec::new());
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::MergeSubagentWorktree(subagent_id) => {
                self.merge_subagent_worktree_with_ctx(window_id, cx, context, &subagent_id)
            }
            CodingMsg::CleanupSubagentWorktree(subagent_id) => {
                self.cleanup_subagent_worktree_with_ctx(window_id, cx, context, &subagent_id)
            }
            CodingMsg::SubagentWorktreeActionCompleted {
                subagent_id,
                action,
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(msg) => {
                        store.tools().subagent_worktree_ids().update(|ids| {
                            ids.retain(|id| id != &subagent_id);
                        });
                        if store.tools().subagent_worktree_diff_id().get_untracked() == subagent_id
                            || (store.tools().subagent_worktree_diff_open().get_untracked()
                                && store
                                    .tools()
                                    .subagent_worktree_diff_title()
                                    .get_untracked()
                                    .contains(&subagent_id))
                        {
                            store.tools().subagent_worktree_diff_open().set(false);
                            store.tools().subagent_worktree_diff_id().set(String::new());
                            store.tools().subagent_worktree_diff_files().set(Vec::new());
                        }
                        self.show_toast(store, "success", msg);
                        if action == "merge" {
                            self.refresh_diff_with_ctx(window_id, cx, context)?;
                            self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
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
            CodingMsg::ActivateWorkspaceTab(path) => {
                self.activate_workspace_tab_with_ctx(window_id, cx, context, &path)
            }
            CodingMsg::CloseWorkspaceTab(path) => {
                self.close_workspace_tab_with_ctx(window_id, cx, context, &path, false)
            }
            CodingMsg::ConfirmCloseDirtyTab { path, save } => {
                self.confirm_close_dirty_tab_with_ctx(window_id, cx, context, &path, save)
            }
            CodingMsg::CancelCloseDirtyTab => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .pending_close_dirty_tab()
                        .set(String::new());
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::RequestCloseFilesPanel => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                Self::sync_active_tab_into_open_files(store);
                let has_dirty = store
                    .tools()
                    .open_files()
                    .get_untracked()
                    .iter()
                    .any(|t| t.dirty);
                if has_dirty {
                    store.tools().pending_close_panel_confirm().set(true);
                    cx.flush_reactive()?;
                    return Ok(());
                }
                let _ =
                    self.handle_shell_message(window_id, cx, context, ShellMsg::CloseRightPanel)?;
                Ok(())
            }
            CodingMsg::SaveAllDirtyWorkspaceFiles { close_panel_after } => self
                .save_all_dirty_workspace_files_with_ctx(window_id, cx, context, close_panel_after),
            CodingMsg::CancelClosePanelConfirm => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .pending_close_panel_confirm()
                        .set(false);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::ConfirmClosePanelDiscard => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .pending_close_panel_confirm()
                        .set(false);
                    cx.flush_reactive()?;
                }
                let _ =
                    self.handle_shell_message(window_id, cx, context, ShellMsg::CloseRightPanel)?;
                Ok(())
            }
            CodingMsg::ResolveWorkspaceFileConflict { path, overwrite } => self
                .resolve_workspace_file_conflict_with_ctx(window_id, cx, context, &path, overwrite),
            CodingMsg::RevealInFileManager(rel_path) => {
                self.reveal_in_file_manager(window_id, cx, &rel_path)
            }
            CodingMsg::ToggleWorkspaceSearchCaseSensitive => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                let next = !store
                    .tools()
                    .workspace_search_case_sensitive()
                    .get_untracked();
                store.tools().workspace_search_case_sensitive().set(next);
                let query = store.tools().workspace_search_query().get_untracked();
                cx.flush_reactive()?;
                if !query.trim().is_empty() {
                    self.search_workspace_content_with_ctx(window_id, cx, context, query, 0)?;
                }
                Ok(())
            }
            CodingMsg::ToggleWorkspaceSearchUseRegex => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                let next = !store.tools().workspace_search_use_regex().get_untracked();
                store.tools().workspace_search_use_regex().set(next);
                let query = store.tools().workspace_search_query().get_untracked();
                cx.flush_reactive()?;
                if !query.trim().is_empty() {
                    self.search_workspace_content_with_ctx(window_id, cx, context, query, 0)?;
                }
                Ok(())
            }
            CodingMsg::SetWorkspaceSearchFileGlob(glob) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().workspace_search_file_glob().set(glob);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::LspGotoDefinition { path, cursor } => {
                let (line, character) =
                    cursor.unwrap_or_else(|| self.resolve_live_editor_cursor(window_id, cx));
                self.lsp_goto_definition_with_ctx(window_id, cx, context, &path, line, character)
            }
            CodingMsg::LspHover { path, cursor } => {
                let (line, character) =
                    cursor.unwrap_or_else(|| self.resolve_live_editor_cursor(window_id, cx));
                self.lsp_hover_with_ctx(window_id, cx, context, &path, line, character)
            }
            CodingMsg::LspFindReferences { path, cursor } => {
                let (line, character) =
                    cursor.unwrap_or_else(|| self.resolve_live_editor_cursor(window_id, cx));
                self.lsp_find_references_with_ctx(window_id, cx, context, &path, line, character)
            }
            CodingMsg::LspRefreshDiagnostics(path) => {
                self.lsp_refresh_diagnostics_with_ctx(window_id, cx, context, &path)
            }
            CodingMsg::LspSyncUnsavedBuffer => {
                self.sync_active_buffer_to_lsp(window_id, cx, context)
            }
            CodingMsg::LspRequestCompletion { path, cursor } => {
                let (line, character) =
                    cursor.unwrap_or_else(|| self.resolve_live_editor_cursor(window_id, cx));
                self.lsp_completion_with_ctx(window_id, cx, context, &path, line, character)
            }
            CodingMsg::LspCompletionsLoaded {
                project_id,
                path,
                items,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if store.shell().active_project_id().get_untracked() == project_id
                        && store.tools().selected_file_path().get_untracked() == path
                    {
                        store.tools().lsp_completions_path().set(path);
                        store.tools().lsp_completions().set(items);
                        cx.flush_reactive()?;
                    }
                }
                Ok(())
            }
            CodingMsg::LspDiagnosticsPushed { path, diagnostics } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    let norm_target = path.trim().replace('\\', "/");
                    let mut merged: Vec<LspDiagnosticRow> = store
                        .tools()
                        .lsp_diagnostics()
                        .get_untracked()
                        .into_iter()
                        .filter(|row| row.path.trim().replace('\\', "/") != norm_target)
                        .collect();
                    merged.extend(diagnostics);
                    merged.truncate(200);
                    if store.tools().lsp_diagnostics().get_untracked() != merged {
                        store.tools().lsp_diagnostics().set(merged);
                        cx.flush_reactive()?;
                    }
                }
                Ok(())
            }
            CodingMsg::WorkspaceFilesWatchTriggered => {
                self.refresh_workspace_files_with_ctx(window_id, cx, context)
            }
            CodingMsg::ExpandFullDiff => self.expand_full_diff_with_ctx(window_id, cx, context),
            CodingMsg::FullDiffLoaded {
                project_id,
                files,
                truncated,
                staged_files,
                staged_truncated,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if store.shell().active_project_id().get_untracked() == project_id {
                        store.tools().diff_files().set(files);
                        store.tools().git_diff_truncated().set(truncated);
                        store.tools().staged_diff_files().set(staged_files);
                        store.tools().staged_diff_truncated().set(staged_truncated);
                        store.tools().diff_full_expanded().set(true);
                        cx.flush_reactive()?;
                    }
                }
                Ok(())
            }
            CodingMsg::InspectGitCommit(hash) => {
                self.inspect_git_commit_with_ctx(window_id, cx, context, &hash)
            }
            CodingMsg::GitCommitInspected {
                project_id,
                hash,
                content,
                truncated,
                error,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if store.shell().active_project_id().get_untracked() == project_id {
                        if let Some(err) = error {
                            self.show_toast(store, "warning", format!("读取提交详情失败：{err}"));
                        } else {
                            store.tools().git_commit_preview_hash().set(hash);
                            store.tools().git_commit_preview_text().set(content);
                            store.tools().git_commit_preview_truncated().set(truncated);
                        }
                        cx.flush_reactive()?;
                        self.sync_window_toast(window_id, cx)?;
                    }
                }
                Ok(())
            }
            CodingMsg::ClearGitCommitPreview => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    store.tools().git_commit_preview_hash().set(String::new());
                    store.tools().git_commit_preview_text().set(String::new());
                    store.tools().git_commit_preview_truncated().set(false);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::LspDefinitionLoaded {
                project_id,
                locations,
                error,
            } => self.handle_lsp_definition_loaded(
                window_id,
                cx,
                context,
                &project_id,
                locations,
                error,
            ),
            CodingMsg::LspHoverLoaded {
                project_id,
                location_label,
                contents,
                error,
            } => self.handle_lsp_hover_loaded(
                window_id,
                cx,
                &project_id,
                location_label,
                contents,
                error,
            ),
            CodingMsg::LspReferencesLoaded {
                project_id,
                query_label,
                locations,
                error,
            } => self.handle_lsp_references_loaded(
                window_id,
                cx,
                &project_id,
                query_label,
                locations,
                error,
            ),
            CodingMsg::ClearLspHover => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .lsp_hover_location()
                        .set(String::new());
                    session
                        .store
                        .tools()
                        .lsp_hover_contents()
                        .set(String::new());
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::ClearLspReferences => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .lsp_references_query()
                        .set(String::new());
                    session.store.tools().lsp_references().set(Vec::new());
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::OpenWorkspaceFileAt {
                path,
                line,
                character,
            } => {
                self.open_workspace_file_at_with_ctx(window_id, cx, context, &path, line, character)
            }
            CodingMsg::WorkspaceFileDiskMetaUpdated {
                project_id,
                rel_path,
                mtime_nanos,
                content_hash,
                lsp_status,
                is_image,
                image_width,
                image_height,
                image_rgba,
            } => self.handle_workspace_file_disk_meta_updated(
                window_id,
                cx,
                &project_id,
                &rel_path,
                mtime_nanos,
                content_hash,
                lsp_status,
                is_image,
                image_width,
                image_height,
                image_rgba,
            ),
            CodingMsg::WorkspaceFileDiskConflictDetected {
                project_id,
                rel_path,
                disk_content,
                disk_mtime_nanos,
                disk_hash,
                from_save,
            } => self.handle_workspace_file_disk_conflict(
                window_id,
                cx,
                &project_id,
                &rel_path,
                disk_content,
                disk_mtime_nanos,
                disk_hash,
                from_save,
            ),
            CodingMsg::LspStatusUpdated {
                project_id,
                rel_path: _,
                status_label,
                diagnostics,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if store.shell().active_project_id().get_untracked() == project_id {
                        store.tools().lsp_status_label().set(status_label);
                        if let Some(rows) = diagnostics
                            && store.tools().lsp_diagnostics().get_untracked() != rows
                        {
                            store.tools().lsp_diagnostics().set(rows);
                        }
                        cx.flush_reactive()?;
                    }
                }
                Ok(())
            }
            CodingMsg::ToggleGitCommitAmend => {
                if let Some(session) = self.windows.get(&window_id) {
                    let next = !session.store.tools().git_commit_amend().get_untracked();
                    session.store.tools().git_commit_amend().set(next);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::ToggleDiffCommitExpanded => {
                if let Some(session) = self.windows.get(&window_id) {
                    let next = !session.store.tools().diff_commit_expanded().get_untracked();
                    session.store.tools().diff_commit_expanded().set(next);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::SetFilesTreeFilter(filter) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().files_tree_filter().set(filter);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::ToggleFilesExpandedDir(dir) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let mut dirs = session.store.tools().files_expanded_dirs().get_untracked();
                    if let Some(pos) = dirs.iter().position(|item| item == &dir) {
                        dirs.remove(pos);
                    } else {
                        dirs.push(dir);
                    }
                    session.store.tools().files_expanded_dirs().set(dirs);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::SetFilesShowAllDiagnostics(show) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().files_show_all_diagnostics().set(show);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::GitGenerateCommitMessage => {
                self.git_generate_commit_message_with_ctx(window_id, cx, context)
            }
            CodingMsg::GitCommitMessageGenerated { project_id, result } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                store.tools().git_commit_generating().set(false);
                if store.shell().active_project_id().get_untracked() == project_id {
                    match result {
                        Ok(msg) => {
                            store.tools().draft_commit_message().set(msg);
                            self.show_toast(store, "success", String::from("已生成提交说明"));
                        }
                        Err(err) => {
                            self.show_toast(store, "error", err);
                        }
                    }
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(())
            }
            CodingMsg::GitPushWithUpstream => {
                self.git_push_with_upstream_with_ctx(window_id, cx, context)
            }
            CodingMsg::GitResolveConflict { path, ours } => {
                self.git_resolve_conflict_with_ctx(window_id, cx, context, &path, ours)
            }
            CodingMsg::GitMergeAbort => self.git_merge_abort_with_ctx(window_id, cx, context),
            CodingMsg::GitRebaseContinue => {
                self.git_rebase_continue_with_ctx(window_id, cx, context)
            }
            CodingMsg::GitDeleteBranch { branch, force } => {
                self.git_delete_branch_with_ctx(window_id, cx, context, &branch, force)
            }
            CodingMsg::GitCheckoutRemoteBranch(remote_ref) => {
                self.git_checkout_remote_branch_with_ctx(window_id, cx, context, &remote_ref)
            }
            CodingMsg::GitStashApply(index) => {
                self.git_stash_apply_with_ctx(window_id, cx, context, index)
            }
            CodingMsg::GitStashDrop(index) => {
                self.git_stash_drop_with_ctx(window_id, cx, context, index)
            }
            CodingMsg::GitStashShow(index) => {
                self.git_stash_show_with_ctx(window_id, cx, context, index)
            }
            CodingMsg::GitStashPreviewLoaded {
                project_id,
                stash_ref,
                files,
                truncated,
                error,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                if store.shell().active_project_id().get_untracked() == project_id {
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                        self.sync_window_toast(window_id, cx)?;
                    } else {
                        store.tools().git_stash_preview_ref().set(stash_ref);
                        store.tools().git_stash_preview_files().set(files);
                        store.tools().git_stash_preview_truncated().set(truncated);
                    }
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::GitStashActionCompleted {
                project_id,
                toast_tone,
                toast_msg,
                git,
                stashes,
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
                    if let Ok(rows) = stashes {
                        store.tools().git_stashes().set(rows);
                    }
                    store.tools().git_stash_preview_ref().set(String::new());
                    store.tools().git_stash_preview_files().set(Vec::new());
                    store.tools().git_stash_preview_truncated().set(false);
                }
                self.show_toast(store, toast_tone, toast_msg);
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::GitWorktreeActionCompleted {
                project_id,
                toast_tone,
                toast_msg,
                git,
                worktrees,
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
                    if let Ok(rows) = worktrees {
                        store.tools().git_worktrees().set(rows);
                    }
                }
                self.show_toast(store, toast_tone, toast_msg);
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(())
            }
            CodingMsg::ToggleGitWorktreeForceRemove => {
                if let Some(session) = self.windows.get(&window_id) {
                    let next = !session
                        .store
                        .tools()
                        .git_worktree_force_remove()
                        .get_untracked();
                    session.store.tools().git_worktree_force_remove().set(next);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::RequestGitInlineConfirm { kind, target } => {
                if let Some(session) = self.windows.get(&window_id) {
                    session.store.tools().pending_git_confirm_kind().set(kind);
                    session
                        .store
                        .tools()
                        .pending_git_confirm_target()
                        .set(target);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::CancelGitInlineConfirm => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .pending_git_confirm_kind()
                        .set(String::new());
                    session
                        .store
                        .tools()
                        .pending_git_confirm_target()
                        .set(String::new());
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::ConfirmGitInlineAction => {
                self.confirm_git_inline_action_with_ctx(window_id, cx, context)
            }
            CodingMsg::RefreshSubagents => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                let active_task = store.shell().active_task_id().get_untracked();
                self.sync_subagents_and_domain(store, &active_task)?;
                if !active_task.is_empty()
                    && let Ok(parsed_task) = TaskId::new(&active_task)
                    && let Ok(view) = self.harness_read().task_trajectory(&parsed_task)
                {
                    store
                        .tools()
                        .trajectory()
                        .set(trajectory_rows_from_view(&view));
                }
                cx.flush_reactive()?;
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
        Self::sync_active_tab_into_open_files(store);
        let active_project = store.shell().active_project_id().get_untracked();
        let tracked_tabs: Vec<(String, bool, u64, bool)> = store
            .tools()
            .open_files()
            .get_untracked()
            .into_iter()
            .filter(|t| !t.is_image && !t.path.trim().is_empty())
            .take(24)
            .map(|t| (t.path, t.dirty, t.disk_hash, t.readonly))
            .collect();
        let active_clean_path = (!store.tools().selected_file_dirty().get_untracked()
            && !store.tools().selected_file_is_image().get_untracked())
        .then(|| store.tools().selected_file_path().get_untracked())
        .filter(|path| !path.trim().is_empty());
        let root_for_watch = self.active_workspace_root(store)?;
        if let Some(ref dir) = root_for_watch
            && dir.is_dir()
        {
            self.ensure_workspace_watcher(dir, context);
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let root = root_for_watch;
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
                if let Some(dir) = root.filter(|d| d.is_dir()) {
                    let mut checked_active = false;
                    for (rel_path, is_dirty, known_hash, readonly_hint) in tracked_tabs {
                        if let Ok((mtime_nanos, disk_hash)) =
                            compute_workspace_file_mtime_and_hash(&dir, &rel_path)
                            && known_hash != 0
                            && disk_hash != known_hash
                            && let Ok((content, truncated, readonly, language)) =
                                read_workspace_file_payload(&dir, &rel_path)
                        {
                            if active_clean_path.as_deref() == Some(rel_path.as_str()) {
                                checked_active = true;
                            }
                            if is_dirty {
                                dispatch_ctx.dispatch(
                                    CodingMsg::WorkspaceFileDiskConflictDetected {
                                        project_id: active_project.clone(),
                                        rel_path,
                                        disk_content: content,
                                        disk_mtime_nanos: mtime_nanos,
                                        disk_hash,
                                        from_save: false,
                                    }
                                    .into(),
                                );
                            } else {
                                let diagnostics =
                                    if !readonly && !readonly_hint && !active_project.is_empty() {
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
                                        project_id: active_project.clone(),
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
                    if !checked_active
                        && let Some(rel_path) = active_clean_path
                        && let Ok((content, truncated, readonly, language)) =
                            read_workspace_file_payload(&dir, &rel_path)
                    {
                        let diagnostics = if !readonly && !active_project.is_empty() {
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
                }
            });
            return Ok(());
        }
        self.refresh_workspace_files_in_store(store)?;
        if let Some(dir) = self.active_workspace_root(store)?.filter(|d| d.is_dir()) {
            self.check_open_tabs_disk_conflicts_sync(store, &dir);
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
        _force_discard_dirty: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let trimmed = rel_path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            Self::clear_selected_file_fields(store);
            cx.flush_reactive()?;
            return Ok(());
        }
        Self::sync_active_tab_into_open_files(store);
        if !store.tools().selected_dir_path().get_untracked().is_empty() {
            store.tools().selected_dir_path().set(String::new());
        }
        if store
            .tools()
            .open_files()
            .get_untracked()
            .iter()
            .any(|t| t.path == trimmed)
        {
            return self.activate_workspace_tab_with_ctx(window_id, cx, context, &trimmed);
        }

        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                if is_workspace_image_file(&trimmed) {
                    match read_workspace_image_payload(&root, &trimmed) {
                        Ok((mtime_nanos, content_hash, width, height, rgba)) => {
                            let label = format!("[图片预览 {width}×{height}]");
                            dispatch_ctx.dispatch(
                                CodingMsg::WorkspaceFileLoaded {
                                    project_id: active_project.clone(),
                                    rel_path: trimmed.clone(),
                                    content: label,
                                    truncated: false,
                                    readonly: true,
                                    language: String::from("image"),
                                    diagnostics: None,
                                }
                                .into(),
                            );
                            dispatch_ctx.dispatch(
                                CodingMsg::WorkspaceFileDiskMetaUpdated {
                                    project_id: active_project,
                                    rel_path: trimmed,
                                    mtime_nanos,
                                    content_hash,
                                    lsp_status: String::from("语言服务：不适用"),
                                    is_image: true,
                                    image_width: width,
                                    image_height: height,
                                    image_rgba: rgba,
                                }
                                .into(),
                            );
                            return;
                        }
                        Err(error) => {
                            dispatch_ctx
                                .dispatch(CodingMsg::WorkspaceFileLoadFailed { error }.into());
                            return;
                        }
                    }
                }
                match read_workspace_file_payload(&root, &trimmed) {
                    Ok((content, truncated, readonly, language)) => {
                        let (mtime_nanos, content_hash) =
                            compute_workspace_file_mtime_and_hash(&root, &trimmed)
                                .unwrap_or((0, 0));
                        let (diagnostics, lsp_status) = if !active_project.is_empty() {
                            WorkspaceSandbox::new(&root)
                                .ok()
                                .map(|sandbox| {
                                    let _ = lsp_manager
                                        .sync_open_document(&sandbox, &trimmed, &content);
                                    let status =
                                        describe_lsp_status(&lsp_manager, &sandbox, &trimmed);
                                    let diags = if !readonly {
                                        collect_lsp_diagnostic_rows(
                                            &lsp_manager,
                                            &sandbox,
                                            &trimmed,
                                            false,
                                        )
                                    } else {
                                        None
                                    };
                                    (diags, status)
                                })
                                .unwrap_or((None, String::from("语言服务：未配置")))
                        } else {
                            (None, String::from("语言服务：未配置"))
                        };
                        dispatch_ctx.dispatch(
                            CodingMsg::WorkspaceFileLoaded {
                                project_id: active_project.clone(),
                                rel_path: trimmed.clone(),
                                content,
                                truncated,
                                readonly,
                                language,
                                diagnostics,
                            }
                            .into(),
                        );
                        dispatch_ctx.dispatch(
                            CodingMsg::WorkspaceFileDiskMetaUpdated {
                                project_id: active_project,
                                rel_path: trimmed,
                                mtime_nanos,
                                content_hash,
                                lsp_status,
                                is_image: false,
                                image_width: 0,
                                image_height: 0,
                                image_rgba: Vec::new(),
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

        if is_workspace_image_file(&trimmed) {
            let (mtime_nanos, content_hash, width, height, rgba) =
                read_workspace_image_payload(&root, &trimmed)
                    .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
            let slot = format!("workspace_img:{active_project}:{trimmed}:{content_hash}");
            self.upload_rgba8_to_all_windows(&slot, width, height, &rgba);
            let label = format!("[图片预览 {width}×{height}]");
            let tab = OpenFileTab {
                path: trimmed.clone(),
                content: label.clone(),
                language: String::from("image"),
                truncated: false,
                readonly: true,
                dirty: false,
                is_image: true,
                image_slot: slot.clone(),
                image_size: Some([width, height]),
                disk_mtime_nanos: mtime_nanos,
                disk_hash: content_hash,
                conflict_detected: false,
                conflict_disk_content: String::new(),
                conflict_disk_mtime_nanos: 0,
                conflict_disk_hash: 0,
            };
            let mut tabs = store.tools().open_files().get_untracked();
            tabs.push(tab.clone());
            store.tools().open_files().set(tabs);
            store.tools().open_files_project_id().set(active_project);
            Self::load_tab_into_selected_fields(store, &tab);
            store
                .tools()
                .lsp_status_label()
                .set(String::from("语言服务：不适用"));
            cx.flush_reactive()?;
            return Ok(());
        }

        let (content, truncated, readonly, language) = read_workspace_file_payload(&root, &trimmed)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
        let (mtime_nanos, content_hash) =
            compute_workspace_file_mtime_and_hash(&root, &trimmed).unwrap_or((0, 0));
        let tab = OpenFileTab {
            path: trimmed,
            content,
            language,
            truncated,
            readonly,
            dirty: false,
            is_image: false,
            image_slot: String::new(),
            image_size: None,
            disk_mtime_nanos: mtime_nanos,
            disk_hash: content_hash,
            conflict_detected: false,
            conflict_disk_content: String::new(),
            conflict_disk_mtime_nanos: 0,
            conflict_disk_hash: 0,
        };
        let mut tabs = store.tools().open_files().get_untracked();
        tabs.push(tab.clone());
        store.tools().open_files().set(tabs);
        store.tools().open_files_project_id().set(active_project);
        Self::load_tab_into_selected_fields(store, &tab);
        if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
            let lsp_manager = self.harness_read().lsp_manager();
            let status = describe_lsp_status(&lsp_manager, &sandbox, &tab.path);
            store.tools().lsp_status_label().set(status);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_diff_layout(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let next = !self.persistence.layout_prefs().diff_split_layout;
        let async_write = self.dispatch_context_for(window_id, None).is_some();
        self.persistence.update_layout_prefs(
            |prefs| prefs.diff_split_layout = next,
            true,
            async_write,
        );
        if store.shell().diff_split_layout().get_untracked() != next {
            store.shell().diff_split_layout().set(next);
        }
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
        let prev_project = store.tools().open_files_project_id().get_untracked();
        if prev_project != active_project_id {
            if !prev_project.is_empty() {
                let current_tabs = store.tools().open_files().get_untracked();
                let current_active = store.tools().selected_file_path().get_untracked();
                let fallback_active = if current_active.is_empty() {
                    current_tabs
                        .iter()
                        .find(|t| t.dirty)
                        .or_else(|| current_tabs.first())
                        .map(|t| t.path.clone())
                        .unwrap_or_default()
                } else {
                    current_active
                };
                let mut stashed = store.tools().stashed_open_files().get_untracked();
                stashed.retain(|entry| entry.project_id != prev_project);
                if !current_tabs.is_empty() {
                    stashed.push(StashedProjectTabs {
                        project_id: prev_project,
                        active_path: fallback_active,
                        tabs: current_tabs,
                    });
                }
                store.tools().stashed_open_files().set(stashed);
            }
            let mut stashed = store.tools().stashed_open_files().get_untracked();
            if let Some(pos) = stashed
                .iter()
                .position(|entry| entry.project_id == active_project_id)
            {
                let restored = stashed.remove(pos);
                store.tools().stashed_open_files().set(stashed);
                store.tools().open_files().set(restored.tabs.clone());
                if let Some(tab) = restored
                    .tabs
                    .iter()
                    .find(|t| t.path == restored.active_path)
                    .or_else(|| restored.tabs.first())
                {
                    Self::load_tab_into_selected_fields(store, tab);
                } else {
                    Self::clear_selected_file_fields(store);
                }
            } else {
                store.tools().open_files().set(Vec::new());
                Self::clear_selected_file_fields(store);
            }
            store
                .tools()
                .open_files_project_id()
                .set(active_project_id.to_owned());
            store.tools().pending_close_dirty_tab().set(String::new());
            store.tools().pending_close_panel_confirm().set(false);
        }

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
            Ok(data) => {
                Self::apply_git_payload(store, data);
                if !store.tools().diff_view_staged().get_untracked() {
                    let focus = store.shell().activity_focus_id().get_untracked();
                    if !focus.is_empty()
                        && store.tools().untracked_preview_path().get_untracked() != focus
                        && store
                            .tools()
                            .git_entries()
                            .get_untracked()
                            .iter()
                            .any(|e| e.bucket == "Untracked" && e.path == focus)
                        && let Some(root) = project_workspace_root(project)
                    {
                        let (lines, is_binary, truncated) =
                            read_untracked_preview_lines(&root, &focus);
                        store.tools().untracked_preview_path().set(focus);
                        store.tools().untracked_preview_lines().set(lines);
                        store.tools().untracked_preview_binary().set(is_binary);
                        store.tools().untracked_preview_truncated().set(truncated);
                    }
                }
            }
            Err(err) => Self::clear_git_state(store, err),
        }
    }

    fn apply_git_payload(store: Store<WorkbenchStore>, payload: GitRefreshPayload) {
        let upstream = payload.upstream.unwrap_or_default();
        if store.tools().git_upstream().get_untracked() != upstream {
            store.tools().git_upstream().set(upstream);
        }
        if store.tools().git_ahead().get_untracked() != payload.ahead {
            store.tools().git_ahead().set(payload.ahead);
        }
        if store.tools().git_behind().get_untracked() != payload.behind {
            store.tools().git_behind().set(payload.behind);
        }
        if store.tools().git_conflicts().get_untracked() != payload.conflicts {
            store.tools().git_conflicts().set(payload.conflicts);
        }
        if store.tools().git_branch_details().get_untracked() != payload.branch_details {
            store
                .tools()
                .git_branch_details()
                .set(payload.branch_details);
        }
        if store.tools().git_remote_branches().get_untracked() != payload.remote_branches {
            store
                .tools()
                .git_remote_branches()
                .set(payload.remote_branches);
        }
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
        if !store.tools().git_upstream().get_untracked().is_empty() {
            store.tools().git_upstream().set(String::new());
        }
        store.tools().git_ahead().set(0);
        store.tools().git_behind().set(0);
        if !store.tools().git_conflicts().get_untracked().is_empty() {
            store.tools().git_conflicts().set(Vec::new());
        }
        if !store
            .tools()
            .git_branch_details()
            .get_untracked()
            .is_empty()
        {
            store.tools().git_branch_details().set(Vec::new());
        }
        if !store
            .tools()
            .git_remote_branches()
            .get_untracked()
            .is_empty()
        {
            store.tools().git_remote_branches().set(Vec::new());
        }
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
        let path = store.tools().selected_file_path().get_untracked();
        if !path.is_empty() && !store.tools().selected_file_readonly().get_untracked() {
            if !store.tools().selected_file_dirty().get_untracked() {
                store.tools().selected_file_dirty().set(true);
            }
            let content = store.tools().selected_file_content().get_untracked();
            let outline = compute_file_outline_rows(&path, &content);
            store.tools().selected_file_outline().set(outline);
            if !store.tools().lsp_completions().get_untracked().is_empty() {
                store.tools().lsp_completions().set(Vec::new());
            }
            Self::sync_active_tab_into_open_files(store);
            self.lsp_sync_at =
                Some(std::time::Instant::now() + std::time::Duration::from_millis(350));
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
        self.save_workspace_file_impl(window_id, cx, context, false)
    }

    fn save_workspace_file_impl(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        force_overwrite: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let files_panel_visible = (store.shell().inspector_visible().get_untracked()
            && store.shell().active_right_panel().get_untracked()
                == crate::store::WorkbenchTab::Files
            && !store.shell().active_tab().get_untracked().is_full_page())
            || store.shell().active_tab().get_untracked() == crate::store::WorkbenchTab::Files;
        if !files_panel_visible && !force_overwrite {
            return Ok(());
        }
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
        let expected_hash = store
            .tools()
            .open_files()
            .get_untracked()
            .iter()
            .find(|t| t.path == rel_path)
            .map(|t| t.disk_hash)
            .unwrap_or(0);
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                if !force_overwrite
                    && expected_hash != 0
                    && let Ok((disk_mtime, disk_hash)) =
                        compute_workspace_file_mtime_and_hash(&root, &rel_path)
                    && disk_hash != expected_hash
                    && let Ok((disk_content, _, _, _)) =
                        read_workspace_file_payload(&root, &rel_path)
                {
                    dispatch_ctx.dispatch(
                        CodingMsg::WorkspaceFileDiskConflictDetected {
                            project_id: active_project,
                            rel_path,
                            disk_content,
                            disk_mtime_nanos: disk_mtime,
                            disk_hash,
                            from_save: true,
                        }
                        .into(),
                    );
                    return;
                }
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

        if !force_overwrite
            && expected_hash != 0
            && let Ok((disk_mtime, disk_hash)) =
                compute_workspace_file_mtime_and_hash(&root, &rel_path)
            && disk_hash != expected_hash
            && let Ok((disk_content, _, _, _)) = read_workspace_file_payload(&root, &rel_path)
        {
            return self.handle_workspace_file_disk_conflict(
                window_id,
                cx,
                &active_project,
                &rel_path,
                disk_content,
                disk_mtime,
                disk_hash,
                true,
            );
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
        let (mtime_nanos, content_hash) =
            compute_workspace_file_mtime_and_hash(&root, &rel_path).unwrap_or((0, 0));
        let mut tabs = store.tools().open_files().get_untracked();
        if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
            tab.content = content;
            tab.dirty = false;
            tab.conflict_detected = false;
            tab.conflict_disk_content.clear();
            tab.disk_mtime_nanos = mtime_nanos;
            tab.disk_hash = content_hash;
            store.tools().open_files().set(tabs);
        }
        store.tools().selected_file_dirty().set(false);
        store.tools().selected_file_disk_conflict().set(false);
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
        let mut current_files = store.tools().workspace_files().get_untracked();
        if ensure_dir_in_workspace_entries(&mut current_files, &rel_path) {
            store.tools().workspace_files().set(current_files);
        }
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
        let mut tabs = store.tools().open_files().get_untracked();
        let mut tabs_changed = false;
        let dir_prefix = format!("{from_rel}/");
        for tab in &mut tabs {
            if !is_dir && tab.path == from_rel {
                tab.path = to_rel.to_owned();
                tab.language = crate::panels::files_view::language_for_path(to_rel)
                    .unwrap_or("")
                    .to_owned();
                tabs_changed = true;
            } else if is_dir && let Some(suffix) = tab.path.strip_prefix(&dir_prefix) {
                tab.path = format!("{to_rel}/{suffix}");
                tab.language = crate::panels::files_view::language_for_path(&tab.path)
                    .unwrap_or("")
                    .to_owned();
                tabs_changed = true;
            }
        }
        if tabs_changed {
            store.tools().open_files().set(tabs);
        }

        let selected_file = store.tools().selected_file_path().get_untracked();
        if selected_file == from_rel {
            store.tools().selected_file_path().set(to_rel.to_owned());
            let lang = crate::panels::files_view::language_for_path(to_rel)
                .unwrap_or("")
                .to_owned();
            store.tools().selected_file_language().set(lang);
        } else if is_dir && let Some(suffix) = selected_file.strip_prefix(&dir_prefix) {
            let next_path = format!("{to_rel}/{suffix}");
            store.tools().selected_file_path().set(next_path);
        }

        let selected_dir = store.tools().selected_dir_path().get_untracked();
        if selected_dir == from_rel {
            store.tools().selected_dir_path().set(to_rel.to_owned());
        } else if is_dir && let Some(suffix) = selected_dir.strip_prefix(&dir_prefix) {
            store
                .tools()
                .selected_dir_path()
                .set(format!("{to_rel}/{suffix}"));
        }
    }

    fn clear_paths_under_deleted_dir(store: Store<WorkbenchStore>, rel_dir: &str) {
        let prefix = format!("{rel_dir}/");
        let mut tabs = store.tools().open_files().get_untracked();
        let before = tabs.len();
        tabs.retain(|tab| tab.path != rel_dir && !tab.path.starts_with(&prefix));
        if tabs.len() != before {
            store.tools().open_files().set(tabs);
        }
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
            if let Some(first_tab) = store.tools().open_files().get_untracked().first().cloned() {
                Self::load_tab_into_selected_fields(store, &first_tab);
            } else {
                Self::clear_selected_file_fields(store);
            }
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
        Self::remove_tab_from_open_files(store, &trimmed);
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
        let amend = store.tools().git_commit_amend().get_untracked();
        let project_id = self.active_project_id_parsed(store)?;
        let trimmed_msg = message.trim().to_owned();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                match guard.workspace_git_commit_with_options(&project_id, &trimmed_msg, amend) {
                    Ok(committed) => {
                        let short_hash: String = committed.commit_hash.chars().take(8).collect();
                        let note = if amend {
                            format!("修订提交成功 ({short_hash})：{}", committed.summary)
                        } else {
                            format!("提交成功 ({short_hash})：{}", committed.summary)
                        };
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
        let committed = self.harness_read().workspace_git_commit_with_options(
            &project_id,
            &trimmed_msg,
            amend,
        )?;
        store.tools().draft_commit_message().set(String::new());
        store.tools().git_commit_amend().set(false);
        self.sync_git_passive(store, project_id.as_str())?;
        let short_hash: String = committed.commit_hash.chars().take(8).collect();
        let note = if amend {
            format!("修订提交成功 ({short_hash})：{}", committed.summary)
        } else {
            format!("提交成功 ({short_hash})：{}", committed.summary)
        };
        self.show_toast(store, "success", note);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_subagents_live_state_from_store(&self, store: Store<WorkbenchStore>) {
        let rows = store.tools().subagents().get_untracked();
        let nodes: Vec<SubagentNode> = rows
            .into_iter()
            .map(|row| SubagentNode {
                subagent_id: row.subagent_id,
                child_session_id: None,
                parent_event_id: None,
                status: match row.status.as_str() {
                    "queued" => lilia_harness::SubAgentRunStatus::Queued,
                    "running" => lilia_harness::SubAgentRunStatus::Running,
                    "completed" => lilia_harness::SubAgentRunStatus::Completed,
                    "failed" => lilia_harness::SubAgentRunStatus::Failed,
                    _ => lilia_harness::SubAgentRunStatus::Cancelled,
                },
                summary: row.summary,
                event_count: row.event_count,
            })
            .collect();
        self.sync_subagents_live_state(store, &nodes);
    }

    pub(super) fn sync_subagents_live_state(
        &self,
        store: Store<WorkbenchStore>,
        subagents: &[SubagentNode],
    ) {
        let mut roles = store.tools().subagent_roles().get_untracked();
        let mut roles_changed = false;
        for node in subagents {
            if let Some(role) = extract_subagent_role_from_summary(&node.summary)
                && roles.get(&node.subagent_id).map(String::as_str) != Some(role.as_str())
            {
                roles.insert(node.subagent_id.clone(), role);
                roles_changed = true;
            }
        }
        if roles_changed {
            store.tools().subagent_roles().set(roles);
        }

        let harness = self.harness_read();
        let mut worktree_ids = Vec::new();
        for node in subagents {
            if harness
                .inspect_subagent_worktree_diff(&node.subagent_id)
                .is_ok()
                && !worktree_ids.contains(&node.subagent_id)
            {
                worktree_ids.push(node.subagent_id.clone());
            }
        }
        if store.tools().subagent_worktree_ids().get_untracked() != worktree_ids {
            store.tools().subagent_worktree_ids().set(worktree_ids);
        }

        let expanded = store.tools().expanded_subagent_id().get_untracked();
        if !expanded.is_empty()
            && let Ok(entries) = harness.subagent_transcript(&expanded)
        {
            let rows: Vec<crate::store::SubagentTranscriptRow> = entries
                .into_iter()
                .enumerate()
                .map(|(idx, entry)| crate::store::SubagentTranscriptRow {
                    id: format!("{expanded}:{idx}"),
                    role: entry.role,
                    content: entry.content,
                })
                .collect();
            if store.tools().active_subagent_transcript().get_untracked() != rows {
                store.tools().active_subagent_transcript().set(rows);
            }
        }
    }

    fn auto_load_focused_untracked_preview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.tools().diff_view_staged().get_untracked() {
            return Ok(());
        }
        let focus = store.shell().activity_focus_id().get_untracked();
        if focus.is_empty() || store.tools().untracked_preview_path().get_untracked() == focus {
            return Ok(());
        }
        let is_untracked = store
            .tools()
            .git_entries()
            .get_untracked()
            .iter()
            .any(|e| e.bucket == "Untracked" && e.path == focus);
        if is_untracked {
            self.load_untracked_diff_preview_with_ctx(window_id, cx, context, &focus)?;
        }
        Ok(())
    }

    fn search_workspace_content_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        query: String,
        offset: usize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = query.trim().to_owned();
        store.tools().workspace_search_query().set(trimmed.clone());
        if trimmed.is_empty() {
            store.tools().workspace_search_loading().set(false);
            store.tools().workspace_search_offset().set(0);
            store.tools().workspace_search_hits().set(Vec::new());
            store.tools().workspace_search_has_more().set(false);
            store.tools().workspace_search_skipped_files().set(0);
            store.tools().workspace_search_error().set(String::new());
            cx.flush_reactive()?;
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            store.tools().workspace_search_loading().set(false);
            store
                .tools()
                .workspace_search_error()
                .set(String::from("请先打开绑定工作区的项目"));
            cx.flush_reactive()?;
            return Ok(());
        };
        let case_sensitive = store
            .tools()
            .workspace_search_case_sensitive()
            .get_untracked();
        let use_regex = store.tools().workspace_search_use_regex().get_untracked();
        let file_glob = store.tools().workspace_search_file_glob().get_untracked();

        store.tools().workspace_search_loading().set(true);
        store.tools().workspace_search_error().set(String::new());
        cx.flush_reactive()?;

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let (hits, has_more, skipped_files, error) = run_workspace_content_search(
                    &root,
                    &trimmed,
                    offset,
                    WORKSPACE_SEARCH_PAGE_SIZE,
                    case_sensitive,
                    use_regex,
                    &file_glob,
                );
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceContentSearchLoaded {
                        query: trimmed,
                        offset,
                        hits,
                        has_more,
                        skipped_files,
                        error,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        let (hits, has_more, skipped_files, error) = run_workspace_content_search(
            &root,
            &trimmed,
            offset,
            WORKSPACE_SEARCH_PAGE_SIZE,
            case_sensitive,
            use_regex,
            &file_glob,
        );
        store.tools().workspace_search_loading().set(false);
        store.tools().workspace_search_offset().set(offset);
        store.tools().workspace_search_hits().set(hits);
        store.tools().workspace_search_has_more().set(has_more);
        store
            .tools()
            .workspace_search_skipped_files()
            .set(skipped_files);
        store
            .tools()
            .workspace_search_error()
            .set(error.unwrap_or_default());
        cx.flush_reactive()?;
        Ok(())
    }

    fn open_workspace_search_hit_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
    ) -> Result<(), DesktopError> {
        let normalized = path.trim().replace('\\', "/");
        if normalized.is_empty() {
            return Ok(());
        }
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            let next_seq = store
                .tools()
                .pending_editor_jump()
                .get_untracked()
                .map(|(_, _, _, seq)| seq.wrapping_add(1))
                .unwrap_or(1)
                .max(1);
            store.tools().pending_editor_jump().set(Some((
                normalized.clone(),
                line.max(1),
                1,
                next_seq,
            )));
            if store.tools().selected_file_path().get_untracked() == normalized {
                cx.flush_reactive()?;
                return Ok(());
            }
        }
        self.select_workspace_file_with_ctx(window_id, cx, context, &normalized)
    }

    fn git_transfer_action_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        op: &'static str,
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
                let transfer = match op {
                    "fetch" => guard.workspace_git_fetch(&project_id, None, false),
                    "pull" => guard.workspace_git_pull(&project_id, None, None, false),
                    _ => guard.workspace_git_push(&project_id, None, None, false),
                };
                match transfer {
                    Ok(res) => {
                        let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitActionCompleted {
                                project_id: project_id.as_str().to_owned(),
                                toast_tone: "success",
                                toast_msg: format_git_transfer_toast(op, &res.summary),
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
        let res = {
            let guard = self.harness_read();
            match op {
                "fetch" => guard.workspace_git_fetch(&project_id, None, false)?,
                "pull" => guard.workspace_git_pull(&project_id, None, None, false)?,
                _ => guard.workspace_git_push(&project_id, None, None, false)?,
            }
        };
        self.sync_git_passive(store, project_id.as_str())?;
        self.show_toast(
            store,
            "success",
            format_git_transfer_toast(op, &res.summary),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    fn git_stash_push_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: Option<String>,
    ) -> Result<(), DesktopError> {
        let cleaned = message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.run_git_stash_action_seq(
            window_id,
            cx,
            context,
            "success",
            String::from("已将工作区更改暂存到 Stash"),
            move |h, pid| {
                h.workspace_git_stash_push(pid, cleaned.as_deref(), false)
                    .map(|_| ())
            },
        )
    }

    fn git_stash_pop_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let msg = match index {
            Some(idx) => format!("已恢复并弹出 stash@{{{idx}}}"),
            None => String::from("已恢复并弹出最新 Stash"),
        };
        self.run_git_stash_action_seq(window_id, cx, context, "success", msg, move |h, pid| {
            h.workspace_git_stash_pop(pid, index).map(|_| ())
        })
    }

    fn git_stash_apply_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let msg = match index {
            Some(idx) => format!("已应用 stash@{{{idx}}}"),
            None => String::from("已应用最新 Stash"),
        };
        self.run_git_stash_action_seq(window_id, cx, context, "success", msg, move |h, pid| {
            h.workspace_git_stash_apply(pid, index).map(|_| ())
        })
    }

    fn git_stash_drop_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let msg = match index {
            Some(idx) => format!("已删除 stash@{{{idx}}}"),
            None => String::from("已删除最新 Stash"),
        };
        self.run_git_stash_action_seq(window_id, cx, context, "info", msg, move |h, pid| {
            h.workspace_git_stash_drop(pid, index).map(|_| ())
        })
    }

    fn run_git_stash_action_seq(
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
                let (tone, msg) = match action(&guard, &project_id) {
                    Ok(()) => (toast_tone, toast_msg),
                    Err(err) => ("error", err.to_string()),
                };
                let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                let stashes = load_git_stash_rows(&guard, &project_id);
                dispatch_ctx.dispatch(
                    CodingMsg::GitStashActionCompleted {
                        project_id: project_id.as_str().to_owned(),
                        toast_tone: tone,
                        toast_msg: msg,
                        git,
                        stashes,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        {
            let guard = self.harness_read();
            action(&guard, &project_id)?;
        }
        self.sync_git_passive(store, project_id.as_str())?;
        let stashes = load_git_stash_rows(&self.harness_read(), &project_id)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
        store.tools().git_stashes().set(stashes);
        self.show_toast(store, toast_tone, toast_msg);
        cx.flush_reactive()?;
        Ok(())
    }

    fn refresh_git_stashes_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Ok(project_id) = self.active_project_id_parsed(store) else {
            store.tools().git_stashes().set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        };
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = guard
                    .workspace_git_stash_list(&project_id)
                    .map(|items| {
                        items
                            .into_iter()
                            .map(|entry| GitStashEntryRow {
                                index: entry.index,
                                reference: entry.reference,
                                branch: entry.branch.unwrap_or_default(),
                                message: entry.message,
                            })
                            .collect()
                    })
                    .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(
                    CodingMsg::GitStashesLoaded {
                        project_id: project_id.as_str().to_owned(),
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let rows: Vec<GitStashEntryRow> = self
            .harness_read()
            .workspace_git_stash_list(&project_id)?
            .into_iter()
            .map(|entry| GitStashEntryRow {
                index: entry.index,
                reference: entry.reference,
                branch: entry.branch.unwrap_or_default(),
                message: entry.message,
            })
            .collect();
        store.tools().git_stashes().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }

    fn refresh_git_log_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Ok(project_id) = self.active_project_id_parsed(store) else {
            store.tools().git_log_entries().set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        };
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = guard
                    .workspace_git_log(&project_id, 50, None)
                    .map(|items| {
                        items
                            .into_iter()
                            .map(|entry| GitLogEntryRow {
                                hash: entry.hash,
                                short_hash: entry.short_hash,
                                author_name: entry.author_name,
                                timestamp: entry.timestamp,
                                subject: entry.subject,
                            })
                            .collect()
                    })
                    .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(
                    CodingMsg::GitLogLoaded {
                        project_id: project_id.as_str().to_owned(),
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let rows: Vec<GitLogEntryRow> = self
            .harness_read()
            .workspace_git_log(&project_id, 50, None)?
            .into_iter()
            .map(|entry| GitLogEntryRow {
                hash: entry.hash,
                short_hash: entry.short_hash,
                author_name: entry.author_name,
                timestamp: entry.timestamp,
                subject: entry.subject,
            })
            .collect();
        store.tools().git_log_entries().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }

    fn refresh_git_worktrees_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Ok(project_id) = self.active_project_id_parsed(store) else {
            store.tools().git_worktrees().set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        };
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = guard
                    .workspace_git_worktree_list(&project_id)
                    .map(|items| {
                        items
                            .into_iter()
                            .map(|wt| GitWorktreeRow {
                                path: wt.path,
                                branch: wt.branch.unwrap_or_default(),
                                head: wt.head.unwrap_or_default(),
                                is_bare: wt.is_bare,
                                is_detached: wt.is_detached,
                                is_locked: wt.is_locked,
                                is_prunable: wt.is_prunable,
                            })
                            .collect()
                    })
                    .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(
                    CodingMsg::GitWorktreesLoaded {
                        project_id: project_id.as_str().to_owned(),
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let rows: Vec<GitWorktreeRow> = self
            .harness_read()
            .workspace_git_worktree_list(&project_id)?
            .into_iter()
            .map(|wt| GitWorktreeRow {
                path: wt.path,
                branch: wt.branch.unwrap_or_default(),
                head: wt.head.unwrap_or_default(),
                is_bare: wt.is_bare,
                is_detached: wt.is_detached,
                is_locked: wt.is_locked,
                is_prunable: wt.is_prunable,
            })
            .collect();
        store.tools().git_worktrees().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }

    fn git_worktree_add_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: String,
        branch: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed_path = path.trim().to_owned();
        if trimmed_path.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入工作树路径",
            ))));
        }
        let trimmed_branch = branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        store.tools().draft_worktree_path().set(String::new());
        store.tools().draft_worktree_branch().set(String::new());
        let msg = format!("已创建工作树：{trimmed_path}");
        self.run_git_worktree_action_seq(window_id, cx, context, "success", msg, move |h, pid| {
            let approved_root = h.paths().home().join("worktrees");
            h.workspace_git_worktree_add_under(
                pid,
                &approved_root,
                Path::new(&trimmed_path),
                trimmed_branch.as_deref(),
            )
            .map(|_| ())
        })
    }

    fn git_worktree_remove_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let force = session
            .store
            .tools()
            .git_worktree_force_remove()
            .get_untracked();
        let trimmed = path.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let msg = if force {
            format!("已强制移除工作树：{trimmed}")
        } else {
            format!("已移除工作树：{trimmed}")
        };
        self.run_git_worktree_action_seq(window_id, cx, context, "info", msg, move |h, pid| {
            let approved_root = h.paths().home().join("worktrees");
            h.workspace_git_worktree_remove_under(pid, &approved_root, Path::new(&trimmed), force)
        })
    }

    fn run_git_worktree_action_seq(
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
                let (tone, msg) = match action(&guard, &project_id) {
                    Ok(()) => (toast_tone, toast_msg),
                    Err(err) => ("error", err.to_string()),
                };
                let git = compute_git_refresh_payload(&guard, &project_id).map(Box::new);
                let worktrees = load_git_worktree_rows(&guard, &project_id);
                dispatch_ctx.dispatch(
                    CodingMsg::GitWorktreeActionCompleted {
                        project_id: project_id.as_str().to_owned(),
                        toast_tone: tone,
                        toast_msg: msg,
                        git,
                        worktrees,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        {
            let guard = self.harness_read();
            action(&guard, &project_id)?;
        }
        self.sync_git_passive(store, project_id.as_str())?;
        let worktrees = load_git_worktree_rows(&self.harness_read(), &project_id)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
        store.tools().git_worktrees().set(worktrees);
        self.show_toast(store, toast_tone, toast_msg);
        cx.flush_reactive()?;
        Ok(())
    }

    fn inspect_subagent_worktree_diff_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        subagent_id: &str,
    ) -> Result<(), DesktopError> {
        let id = subagent_id.trim().to_owned();
        if id.is_empty() {
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = guard
                    .inspect_subagent_worktree_diff(&id)
                    .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(
                    CodingMsg::SubagentWorktreeDiffLoaded {
                        subagent_id: id,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let result = self
            .harness_read()
            .inspect_subagent_worktree_diff(&id)
            .map_err(|err| err.to_string());
        self.handle_coding_message(
            window_id,
            cx,
            context,
            CodingMsg::SubagentWorktreeDiffLoaded {
                subagent_id: id,
                result,
            },
        )
    }

    fn merge_subagent_worktree_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        subagent_id: &str,
    ) -> Result<(), DesktopError> {
        let id = subagent_id.trim().to_owned();
        if id.is_empty() {
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = guard
                    .merge_subagent_worktree(&id, true)
                    .map(|res| {
                        format!(
                            "已合并子代理工作树变更（{} 个文件）",
                            res.applied_files.len()
                        )
                    })
                    .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(
                    CodingMsg::SubagentWorktreeActionCompleted {
                        subagent_id: id,
                        action: "merge",
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let result = self
            .harness_read()
            .merge_subagent_worktree(&id, true)
            .map(|res| {
                format!(
                    "已合并子代理工作树变更（{} 个文件）",
                    res.applied_files.len()
                )
            })
            .map_err(|err| err.to_string());
        self.handle_coding_message(
            window_id,
            cx,
            context,
            CodingMsg::SubagentWorktreeActionCompleted {
                subagent_id: id,
                action: "merge",
                result,
            },
        )
    }

    fn cleanup_subagent_worktree_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        subagent_id: &str,
    ) -> Result<(), DesktopError> {
        let id = subagent_id.trim().to_owned();
        if id.is_empty() {
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = guard
                    .cleanup_subagent_worktree(&id)
                    .map(|removed| {
                        if removed {
                            String::from("已清理子代理工作树")
                        } else {
                            String::from("该子代理无待清理工作树")
                        }
                    })
                    .map_err(|err| err.to_string());
                dispatch_ctx.dispatch(
                    CodingMsg::SubagentWorktreeActionCompleted {
                        subagent_id: id,
                        action: "cleanup",
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let result = self
            .harness_read()
            .cleanup_subagent_worktree(&id)
            .map(|removed| {
                if removed {
                    String::from("已清理子代理工作树")
                } else {
                    String::from("该子代理无待清理工作树")
                }
            })
            .map_err(|err| err.to_string());
        self.handle_coding_message(
            window_id,
            cx,
            context,
            CodingMsg::SubagentWorktreeActionCompleted {
                subagent_id: id,
                action: "cleanup",
                result,
            },
        )
    }

    // === Wave 2 Multi-Tab, Conflict Detection, Image Preview, LSP & Git Extensions ===

    fn sync_active_tab_into_open_files(store: Store<WorkbenchStore>) {
        let active_path = store.tools().selected_file_path().get_untracked();
        if active_path.is_empty() {
            return;
        }
        let mut tabs = store.tools().open_files().get_untracked();
        if let Some(tab) = tabs.iter_mut().find(|t| t.path == active_path) {
            let content = store.tools().selected_file_content().get_untracked();
            let dirty = store.tools().selected_file_dirty().get_untracked();
            let conflict = store.tools().selected_file_disk_conflict().get_untracked();
            if tab.content != content || tab.dirty != dirty || tab.conflict_detected != conflict {
                tab.content = content;
                tab.dirty = dirty;
                tab.conflict_detected = conflict;
                store.tools().open_files().set(tabs);
            }
        }
    }

    fn load_tab_into_selected_fields(store: Store<WorkbenchStore>, tab: &OpenFileTab) {
        store.tools().selected_file_path().set(tab.path.clone());
        store
            .tools()
            .selected_file_content()
            .set(tab.content.clone());
        store
            .tools()
            .selected_file_language()
            .set(tab.language.clone());
        store.tools().selected_file_truncated().set(tab.truncated);
        store.tools().selected_file_readonly().set(tab.readonly);
        store.tools().selected_file_dirty().set(tab.dirty);
        store.tools().selected_file_is_image().set(tab.is_image);
        store
            .tools()
            .selected_file_image_slot()
            .set(tab.image_slot.clone());
        store.tools().selected_file_image_size().set(tab.image_size);
        store
            .tools()
            .selected_file_disk_conflict()
            .set(tab.conflict_detected);
        let outline = if tab.readonly || tab.is_image {
            Vec::new()
        } else {
            compute_file_outline_rows(&tab.path, &tab.content)
        };
        store.tools().selected_file_outline().set(outline);
        store.tools().lsp_completions_path().set(String::new());
        store.tools().lsp_completions().set(Vec::new());
        store.tools().lsp_hover_location().set(String::new());
        store.tools().lsp_hover_contents().set(String::new());
    }

    fn clear_selected_file_fields(store: Store<WorkbenchStore>) {
        store.tools().selected_file_path().set(String::new());
        store.tools().selected_file_content().set(String::new());
        store.tools().selected_file_language().set(String::new());
        store.tools().selected_file_truncated().set(false);
        store.tools().selected_file_readonly().set(false);
        store.tools().selected_file_dirty().set(false);
        store.tools().selected_file_is_image().set(false);
        store.tools().selected_file_image_slot().set(String::new());
        store.tools().selected_file_image_size().set(None);
        store.tools().selected_file_disk_conflict().set(false);
        store.tools().selected_file_outline().set(Vec::new());
        store.tools().lsp_completions_path().set(String::new());
        store.tools().lsp_completions().set(Vec::new());
        store.tools().lsp_hover_location().set(String::new());
        store.tools().lsp_hover_contents().set(String::new());
    }

    fn remove_tab_from_open_files(store: Store<WorkbenchStore>, rel_path: &str) {
        let mut tabs = store.tools().open_files().get_untracked();
        let Some(pos) = tabs.iter().position(|t| t.path == rel_path) else {
            if store.tools().selected_file_path().get_untracked() == rel_path {
                Self::clear_selected_file_fields(store);
            }
            return;
        };
        tabs.remove(pos);
        store.tools().open_files().set(tabs.clone());
        if store.tools().pending_close_dirty_tab().get_untracked() == rel_path {
            store.tools().pending_close_dirty_tab().set(String::new());
        }
        if store.tools().selected_file_path().get_untracked() == rel_path {
            if tabs.is_empty() {
                Self::clear_selected_file_fields(store);
            } else {
                let next_idx = pos.min(tabs.len() - 1);
                Self::load_tab_into_selected_fields(store, &tabs[next_idx]);
            }
        }
    }

    fn read_workspace_file_mtime_and_hash(
        &self,
        store: Store<WorkbenchStore>,
        rel_path: &str,
    ) -> (u128, u64) {
        let Ok(Some(root)) = self.active_workspace_root(store) else {
            return (0, 0);
        };
        compute_workspace_file_mtime_and_hash(&root, rel_path).unwrap_or((0, 0))
    }

    fn check_open_tabs_disk_conflicts_sync(&self, store: Store<WorkbenchStore>, root: &Path) {
        let active_path = store.tools().selected_file_path().get_untracked();
        let mut tabs = store.tools().open_files().get_untracked();
        let mut changed = false;
        for tab in &mut tabs {
            if tab.is_image || tab.path.is_empty() {
                continue;
            }
            let Ok((mtime_nanos, disk_hash)) =
                compute_workspace_file_mtime_and_hash(root, &tab.path)
            else {
                continue;
            };
            if tab.disk_hash == 0 || disk_hash == tab.disk_hash {
                continue;
            }
            let Ok((disk_content, truncated, readonly, language)) =
                read_workspace_file_payload(root, &tab.path)
            else {
                continue;
            };
            if tab.dirty {
                tab.conflict_detected = true;
                tab.conflict_disk_content = disk_content;
                tab.conflict_disk_mtime_nanos = mtime_nanos;
                tab.conflict_disk_hash = disk_hash;
                if tab.path == active_path {
                    store.tools().selected_file_disk_conflict().set(true);
                }
                changed = true;
            } else {
                tab.content = disk_content.clone();
                tab.truncated = truncated;
                tab.readonly = readonly;
                tab.language = language.clone();
                tab.disk_mtime_nanos = mtime_nanos;
                tab.disk_hash = disk_hash;
                tab.conflict_detected = false;
                if tab.path == active_path {
                    store.tools().selected_file_content().set(disk_content);
                    store.tools().selected_file_truncated().set(truncated);
                    store.tools().selected_file_readonly().set(readonly);
                    store.tools().selected_file_language().set(language);
                    store.tools().selected_file_disk_conflict().set(false);
                }
                changed = true;
            }
        }
        if changed {
            store.tools().open_files().set(tabs);
        }
    }

    fn activate_workspace_tab_with_ctx(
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
        Self::sync_active_tab_into_open_files(store);
        let tabs = store.tools().open_files().get_untracked();
        let Some(tab) = tabs.iter().find(|t| t.path == rel_path).cloned() else {
            return self.select_workspace_file_with_ctx(window_id, cx, context, rel_path);
        };
        Self::load_tab_into_selected_fields(store, &tab);
        let active_project = store.shell().active_project_id().get_untracked();
        if !tab.is_image
            && let Some(root) = self.active_workspace_root(store)?
            && let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context)
        {
            let lsp_manager = self.harness_read().lsp_manager();
            let rel_owned = tab.path.clone();
            let known_hash = tab.disk_hash;
            let is_dirty = tab.dirty;
            let readonly = tab.readonly;
            std::thread::spawn(move || {
                if let Ok((mtime_nanos, disk_hash)) =
                    compute_workspace_file_mtime_and_hash(&root, &rel_owned)
                    && known_hash != 0
                    && disk_hash != known_hash
                    && let Ok((content, truncated, ro, language)) =
                        read_workspace_file_payload(&root, &rel_owned)
                {
                    if is_dirty {
                        dispatch_ctx.dispatch(
                            CodingMsg::WorkspaceFileDiskConflictDetected {
                                project_id: active_project.clone(),
                                rel_path: rel_owned.clone(),
                                disk_content: content,
                                disk_mtime_nanos: mtime_nanos,
                                disk_hash,
                                from_save: false,
                            }
                            .into(),
                        );
                    } else {
                        dispatch_ctx.dispatch(
                            CodingMsg::WorkspaceFileAutoReloaded {
                                project_id: active_project.clone(),
                                rel_path: rel_owned.clone(),
                                content,
                                truncated,
                                readonly: ro,
                                language,
                                diagnostics: None,
                            }
                            .into(),
                        );
                    }
                }
                if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
                    let status_label = describe_lsp_status(&lsp_manager, &sandbox, &rel_owned);
                    let diagnostics = if !readonly {
                        collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &rel_owned, false)
                    } else {
                        None
                    };
                    dispatch_ctx.dispatch(
                        CodingMsg::LspStatusUpdated {
                            project_id: active_project,
                            rel_path: rel_owned,
                            status_label,
                            diagnostics,
                        }
                        .into(),
                    );
                }
            });
        } else if !tab.is_image
            && let Some(root) = self.active_workspace_root(store)?
        {
            self.check_open_tabs_disk_conflicts_sync(store, &root);
            if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
                let lsp_manager = self.harness_read().lsp_manager();
                store.tools().lsp_status_label().set(describe_lsp_status(
                    &lsp_manager,
                    &sandbox,
                    &tab.path,
                ));
            }
        } else if tab.is_image {
            store
                .tools()
                .lsp_status_label()
                .set(String::from("语言服务：不适用"));
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn close_workspace_tab_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        _context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rel_path: &str,
        force: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        Self::sync_active_tab_into_open_files(store);
        let tabs = store.tools().open_files().get_untracked();
        if let Some(tab) = tabs.iter().find(|t| t.path == rel_path)
            && tab.dirty
            && !force
        {
            store
                .tools()
                .pending_close_dirty_tab()
                .set(rel_path.to_owned());
            cx.flush_reactive()?;
            return Ok(());
        }
        Self::remove_tab_from_open_files(store, rel_path);
        if let Ok(Some(root)) = self.active_workspace_root(store) {
            let lsp_manager = self.harness_read().lsp_manager();
            let rel_owned = rel_path.trim().replace('\\', "/");
            std::thread::spawn(move || {
                if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
                    let _ = lsp_manager.close_document(&sandbox, &rel_owned);
                }
            });
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn confirm_close_dirty_tab_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rel_path: &str,
        save: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        Self::sync_active_tab_into_open_files(store);
        store.tools().pending_close_dirty_tab().set(String::new());
        if save {
            let tabs = store.tools().open_files().get_untracked();
            if let Some(tab) = tabs.iter().find(|t| t.path == rel_path) {
                let Some(root) = self.active_workspace_root(store)? else {
                    return Ok(());
                };
                let sandbox = WorkspaceSandbox::new(&root)
                    .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
                sandbox
                    .write_atomic(rel_path, tab.content.as_bytes())
                    .map_err(|err| {
                        DesktopError::Harness(HarnessError::Agent(format!(
                            "保存文件失败 {rel_path}: {err}"
                        )))
                    })?;
                if let Ok(project_id) = self.active_project_id_parsed(store) {
                    let _ = self
                        .harness_read()
                        .notify_project_file_saved(&project_id, rel_path);
                }
                self.show_toast(store, "success", format!("已保存并关闭：{rel_path}"));
                let _ = self.refresh_diff_with_ctx(window_id, cx, context);
            }
        }
        Self::remove_tab_from_open_files(store, rel_path);
        if let Ok(Some(root)) = self.active_workspace_root(store) {
            let lsp_manager = self.harness_read().lsp_manager();
            let rel_owned = rel_path.trim().replace('\\', "/");
            std::thread::spawn(move || {
                if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
                    let _ = lsp_manager.close_document(&sandbox, &rel_owned);
                }
            });
        }
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    fn save_all_dirty_workspace_files_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        close_panel_after: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        Self::sync_active_tab_into_open_files(store);
        store.tools().pending_close_panel_confirm().set(false);
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let sandbox = WorkspaceSandbox::new(&root)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        let mut tabs = store.tools().open_files().get_untracked();
        let mut saved_count = 0usize;
        let active_path = store.tools().selected_file_path().get_untracked();
        for tab in &mut tabs {
            if tab.dirty && !tab.readonly && !tab.is_image {
                sandbox
                    .write_atomic(&tab.path, tab.content.as_bytes())
                    .map_err(|err| {
                        DesktopError::Harness(HarnessError::Agent(format!(
                            "保存文件失败 {}: {err}",
                            tab.path
                        )))
                    })?;
                let (mtime_nanos, hash) =
                    compute_workspace_file_mtime_and_hash(&root, &tab.path).unwrap_or((0, 0));
                tab.dirty = false;
                tab.conflict_detected = false;
                tab.conflict_disk_content.clear();
                tab.disk_mtime_nanos = mtime_nanos;
                tab.disk_hash = hash;
                if tab.path == active_path {
                    store.tools().selected_file_dirty().set(false);
                    store.tools().selected_file_disk_conflict().set(false);
                }
                saved_count += 1;
            }
        }
        store.tools().open_files().set(tabs);
        if saved_count > 0 {
            self.show_toast(
                store,
                "success",
                format!("已保存 {saved_count} 个未保存文件"),
            );
            let _ = self.refresh_diff_with_ctx(window_id, cx, context);
        }
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        if close_panel_after {
            self.handle_shell_message(window_id, cx, context, ShellMsg::CloseRightPanel)?;
        }
        Ok(())
    }

    fn resolve_workspace_file_conflict_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rel_path: &str,
        overwrite: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if overwrite {
            if store.tools().selected_file_path().get_untracked() != rel_path {
                self.activate_workspace_tab_with_ctx(window_id, cx, context, rel_path)?;
            }
            return self.save_workspace_file_impl(window_id, cx, context, true);
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let (content, truncated, readonly, language) = read_workspace_file_payload(&root, rel_path)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
        let (mtime_nanos, disk_hash) =
            compute_workspace_file_mtime_and_hash(&root, rel_path).unwrap_or((0, 0));
        let mut tabs = store.tools().open_files().get_untracked();
        if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
            tab.content = content.clone();
            tab.truncated = truncated;
            tab.readonly = readonly;
            tab.language = language.clone();
            tab.dirty = false;
            tab.conflict_detected = false;
            tab.conflict_disk_content.clear();
            tab.disk_mtime_nanos = mtime_nanos;
            tab.disk_hash = disk_hash;
            store.tools().open_files().set(tabs);
        }
        if store.tools().selected_file_path().get_untracked() == rel_path {
            store.tools().selected_file_content().set(content);
            store.tools().selected_file_truncated().set(truncated);
            store.tools().selected_file_readonly().set(readonly);
            store.tools().selected_file_language().set(language);
            store.tools().selected_file_dirty().set(false);
            store.tools().selected_file_disk_conflict().set(false);
        }
        self.show_toast(store, "info", format!("已加载磁盘最新内容：{rel_path}"));
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_workspace_file_disk_meta_updated(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        rel_path: &str,
        mtime_nanos: u128,
        content_hash: u64,
        lsp_status: String,
        is_image: bool,
        image_width: u32,
        image_height: u32,
        image_rgba: Vec<u8>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_project_id().get_untracked() != project_id {
            return Ok(());
        }
        let image_slot = if is_image && !image_rgba.is_empty() {
            let slot = format!("workspace_img:{project_id}:{rel_path}:{content_hash}");
            self.upload_rgba8_to_all_windows(&slot, image_width, image_height, &image_rgba);
            slot
        } else {
            String::new()
        };
        let image_size = is_image.then_some([image_width, image_height]);
        let mut tabs = store.tools().open_files().get_untracked();
        if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
            tab.disk_mtime_nanos = mtime_nanos;
            tab.disk_hash = content_hash;
            tab.is_image = is_image;
            tab.image_slot = image_slot.clone();
            tab.image_size = image_size;
            store.tools().open_files().set(tabs);
        }
        if store.tools().selected_file_path().get_untracked() == rel_path {
            store.tools().lsp_status_label().set(lsp_status);
            store.tools().selected_file_is_image().set(is_image);
            store.tools().selected_file_image_slot().set(image_slot);
            store.tools().selected_file_image_size().set(image_size);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_workspace_file_disk_conflict(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        rel_path: &str,
        disk_content: String,
        disk_mtime_nanos: u128,
        disk_hash: u64,
        from_save: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_project_id().get_untracked() != project_id {
            return Ok(());
        }
        let mut tabs = store.tools().open_files().get_untracked();
        if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
            tab.conflict_detected = true;
            tab.conflict_disk_content = disk_content;
            tab.conflict_disk_mtime_nanos = disk_mtime_nanos;
            tab.conflict_disk_hash = disk_hash;
            store.tools().open_files().set(tabs);
        }
        if store.tools().selected_file_path().get_untracked() == rel_path {
            store.tools().selected_file_disk_conflict().set(true);
        }
        if from_save {
            self.show_toast(
                store,
                "warning",
                format!("保存前检测到磁盘文件已被外部修改：{rel_path}"),
            );
            self.sync_window_toast(window_id, cx)?;
        }
        cx.flush_reactive()?;
        Ok(())
    }

    fn reveal_in_file_manager(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let trimmed = rel_path.trim().replace('\\', "/");
        let target = if trimmed.is_empty() {
            root
        } else {
            let sandbox = WorkspaceSandbox::new(&root)
                .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
            sandbox
                .resolve_existing(&trimmed)
                .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?
        };
        let spawn_result = reveal_path_in_system_file_manager(&target);
        if let Err(err) = spawn_result {
            self.show_toast(store, "error", err);
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
        }
        Ok(())
    }

    pub(super) fn open_workspace_file_at_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line_one_based: u32,
        character_one_based: u32,
    ) -> Result<(), DesktopError> {
        let normalized = path.trim().replace('\\', "/");
        if normalized.is_empty() {
            return Ok(());
        }
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            let next_seq = store
                .tools()
                .pending_editor_jump()
                .get_untracked()
                .map(|(_, _, _, seq)| seq.saturating_add(1))
                .unwrap_or(1);
            store.tools().pending_editor_jump().set(Some((
                normalized.clone(),
                line_one_based.max(1),
                character_one_based.max(1),
                next_seq,
            )));
            if store.tools().selected_file_path().get_untracked() == normalized {
                cx.flush_reactive()?;
                return Ok(());
            }
        }
        self.select_workspace_file_with_ctx(window_id, cx, context, &normalized)
    }

    pub(crate) fn resolve_live_editor_cursor(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> (u32, u32) {
        let Some(session) = self.windows.get(&window_id) else {
            return (0, 0);
        };
        let Some(node_id) = session
            .targets
            .mounted_node_id(cx.world(), crate::target_ids::FILES_EDITOR)
        else {
            return (0, 0);
        };
        let entity =
            nana_ui::runtime::Entity::<nana_ui::runtime::TextArea>::from_stable_id(node_id);
        cx.read(entity, |ta| {
            let offset = ta.state.selection.focus.min(ta.state.value.len());
            crate::panels::files_view::byte_offset_to_lsp_position(ta.state.value.as_ref(), offset)
        })
        .unwrap_or((0, 0))
    }

    fn lsp_goto_definition_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
        character: u32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let res = WorkspaceSandbox::new(&root)
                    .map_err(|e| e.to_string())
                    .and_then(|sandbox| {
                        lsp_manager
                            .definition(&sandbox, &trimmed, line, character)
                            .map_err(|e| e.to_string())
                    })
                    .map(|locs| {
                        locs.into_iter()
                            .map(|loc| lsp_location_to_row(&root, loc))
                            .collect::<Vec<_>>()
                    });
                let (locations, error) = match res {
                    Ok(locs) => (locs, None),
                    Err(err) => (Vec::new(), Some(err)),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::LspDefinitionLoaded {
                        project_id: active_project,
                        locations,
                        error,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let locations = WorkspaceSandbox::new(&root)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            .and_then(|sandbox| {
                lsp_manager
                    .definition(&sandbox, &trimmed, line, character)
                    .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            })?
            .into_iter()
            .map(|loc| lsp_location_to_row(&root, loc))
            .collect();
        self.handle_lsp_definition_loaded(window_id, cx, context, &active_project, locations, None)
    }

    fn handle_lsp_definition_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        project_id: &str,
        locations: Vec<LspLocationRow>,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_project_id().get_untracked() != project_id {
            return Ok(());
        }
        if let Some(err) = error {
            self.show_toast(store, "warning", format!("转到定义不可用：{err}"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        if locations.is_empty() {
            self.show_toast(store, "info", String::from("未找到符号定义"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        if locations.len() == 1 {
            let loc = &locations[0];
            return self.open_workspace_file_at_with_ctx(
                window_id,
                cx,
                context,
                &loc.path,
                loc.line.saturating_add(1),
                loc.character.saturating_add(1),
            );
        }
        store
            .tools()
            .lsp_references_query()
            .set(format!("定义候选 ({})", locations.len()));
        store.tools().lsp_references().set(locations);
        cx.flush_reactive()?;
        Ok(())
    }

    fn lsp_hover_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
        character: u32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let location_label = format!("{trimmed}:{}:{}", line + 1, character + 1);
        let in_memory_content = (store.tools().selected_file_path().get_untracked() == trimmed)
            .then(|| store.tools().selected_file_content().get_untracked());
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let res = WorkspaceSandbox::new(&root)
                    .map_err(|e| e.to_string())
                    .and_then(|sandbox| {
                        lsp_manager
                            .hover_with_content(
                                &sandbox,
                                &trimmed,
                                in_memory_content.as_deref(),
                                line,
                                character,
                            )
                            .map_err(|e| e.to_string())
                    });
                let (contents, error) = match res {
                    Ok(Some(hover)) => (hover.contents, None),
                    Ok(None) => (String::new(), None),
                    Err(err) => (String::new(), Some(err)),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::LspHoverLoaded {
                        project_id: active_project,
                        location_label,
                        contents,
                        error,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let hover = WorkspaceSandbox::new(&root)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            .and_then(|sandbox| {
                lsp_manager
                    .hover_with_content(
                        &sandbox,
                        &trimmed,
                        in_memory_content.as_deref(),
                        line,
                        character,
                    )
                    .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            })?;
        let contents = hover.map(|h| h.contents).unwrap_or_default();
        self.handle_lsp_hover_loaded(
            window_id,
            cx,
            &active_project,
            location_label,
            contents,
            None,
        )
    }

    fn handle_lsp_hover_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        location_label: String,
        contents: String,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_project_id().get_untracked() != project_id {
            return Ok(());
        }
        if let Some(err) = error {
            self.show_toast(store, "warning", format!("悬停文档不可用：{err}"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        if contents.trim().is_empty() {
            self.show_toast(store, "info", String::from("当前光标位置暂无悬停说明"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        store.tools().lsp_hover_location().set(location_label);
        store.tools().lsp_hover_contents().set(contents);
        cx.flush_reactive()?;
        Ok(())
    }

    fn lsp_find_references_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
        character: u32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let query_label = format!("{trimmed}:{}:{}", line + 1, character + 1);
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let res = WorkspaceSandbox::new(&root)
                    .map_err(|e| e.to_string())
                    .and_then(|sandbox| {
                        lsp_manager
                            .references(&sandbox, &trimmed, line, character, true)
                            .map_err(|e| e.to_string())
                    })
                    .map(|locs| {
                        locs.into_iter()
                            .map(|loc| lsp_location_to_row(&root, loc))
                            .collect::<Vec<_>>()
                    });
                let (locations, error) = match res {
                    Ok(locs) => (locs, None),
                    Err(err) => (Vec::new(), Some(err)),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::LspReferencesLoaded {
                        project_id: active_project,
                        query_label,
                        locations,
                        error,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let locations = WorkspaceSandbox::new(&root)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            .and_then(|sandbox| {
                lsp_manager
                    .references(&sandbox, &trimmed, line, character, true)
                    .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            })?
            .into_iter()
            .map(|loc| lsp_location_to_row(&root, loc))
            .collect();
        self.handle_lsp_references_loaded(
            window_id,
            cx,
            &active_project,
            query_label,
            locations,
            None,
        )
    }

    fn handle_lsp_references_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        query_label: String,
        locations: Vec<LspLocationRow>,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_project_id().get_untracked() != project_id {
            return Ok(());
        }
        if let Some(err) = error {
            self.show_toast(store, "warning", format!("查找引用不可用：{err}"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        if locations.is_empty() {
            self.show_toast(store, "info", String::from("未找到引用位置"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        store
            .tools()
            .lsp_references_query()
            .set(format!("{query_label} · {} 处引用", locations.len()));
        store.tools().lsp_references().set(locations);
        cx.flush_reactive()?;
        Ok(())
    }

    fn lsp_refresh_diagnostics_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let (status_label, diagnostics) = match WorkspaceSandbox::new(&root) {
                    Ok(sandbox) => (
                        describe_lsp_status(&lsp_manager, &sandbox, &trimmed),
                        collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &trimmed, false),
                    ),
                    Err(_) => (String::from("语言服务：未配置"), None),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::LspStatusUpdated {
                        project_id: active_project,
                        rel_path: trimmed,
                        status_label,
                        diagnostics,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
            store.tools().lsp_status_label().set(describe_lsp_status(
                &lsp_manager,
                &sandbox,
                &trimmed,
            ));
            if let Some(rows) = collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &trimmed, false)
            {
                store.tools().lsp_diagnostics().set(rows);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_active_buffer_to_lsp(
        &mut self,
        window_id: WindowId,
        _cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.tools().selected_file_readonly().get_untracked()
            || store.tools().selected_file_is_image().get_untracked()
        {
            return Ok(());
        }
        let rel_path = store.tools().selected_file_path().get_untracked();
        if rel_path.trim().is_empty() {
            return Ok(());
        }
        let content = store.tools().selected_file_content().get_untracked();
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
                    let _ = lsp_manager.notify_document_changed(&sandbox, &rel_path, &content);
                    if let Ok(diags) = lsp_manager.diagnostics_with_content(
                        &sandbox,
                        Some(&rel_path),
                        Some(&content),
                    ) {
                        let rows = diags
                            .into_iter()
                            .flat_map(lsp_file_diagnostics_to_rows)
                            .collect();
                        dispatch_ctx.dispatch(
                            CodingMsg::LspDiagnosticsPushed {
                                path: rel_path,
                                diagnostics: rows,
                            }
                            .into(),
                        );
                    }
                }
            });
        } else if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
            let _ = lsp_manager.notify_document_changed(&sandbox, &rel_path, &content);
        }
        Ok(())
    }

    fn lsp_completion_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
        character: u32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = store.shell().active_project_id().get_untracked();
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let in_memory_content = (store.tools().selected_file_path().get_untracked() == trimmed)
            .then(|| store.tools().selected_file_content().get_untracked());
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let items = WorkspaceSandbox::new(&root)
                    .ok()
                    .and_then(|sandbox| {
                        lsp_manager
                            .completion(
                                &sandbox,
                                &trimmed,
                                in_memory_content.as_deref(),
                                line,
                                character,
                            )
                            .ok()
                    })
                    .unwrap_or_default()
                    .into_iter()
                    .take(24)
                    .map(|item| LspCompletionOptionRow {
                        label: item.label,
                        detail: item.detail.unwrap_or_default(),
                        kind: lsp_completion_kind_label(item.kind),
                        insert_text: item.insert_text.unwrap_or_default(),
                    })
                    .collect();
                dispatch_ctx.dispatch(
                    CodingMsg::LspCompletionsLoaded {
                        project_id: active_project,
                        path: trimmed,
                        items,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let items: Vec<LspCompletionOptionRow> = WorkspaceSandbox::new(&root)
            .ok()
            .and_then(|sandbox| {
                lsp_manager
                    .completion(
                        &sandbox,
                        &trimmed,
                        in_memory_content.as_deref(),
                        line,
                        character,
                    )
                    .ok()
            })
            .unwrap_or_default()
            .into_iter()
            .take(24)
            .map(|item| LspCompletionOptionRow {
                label: item.label,
                detail: item.detail.unwrap_or_default(),
                kind: lsp_completion_kind_label(item.kind),
                insert_text: item.insert_text.unwrap_or_default(),
            })
            .collect();
        store.tools().lsp_completions_path().set(trimmed);
        store.tools().lsp_completions().set(items);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn ensure_workspace_watcher(
        &mut self,
        root: &Path,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) {
        let Ok(canonical) = std::fs::canonicalize(root) else {
            return;
        };
        if self
            .workspace_watcher
            .as_ref()
            .is_some_and(|(watched, _)| watched == &canonical)
        {
            return;
        }
        self.workspace_watcher = None;
        let dirty = std::sync::Arc::clone(&self.workspace_watch_dirty);
        let ctx_opt = context.cloned();
        use notify::Watcher as _;
        let watcher_res = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else {
                return;
            };
            let ignored = !event.paths.is_empty()
                && event.paths.iter().all(|p| {
                    p.components().any(|c| {
                        let s = c.as_os_str().to_string_lossy();
                        s == ".git" || s == "target" || s == "node_modules"
                    })
                });
            if ignored {
                return;
            }
            if matches!(
                event.kind,
                notify::EventKind::Create(_)
                    | notify::EventKind::Modify(_)
                    | notify::EventKind::Remove(_)
            ) && !dirty.swap(true, std::sync::atomic::Ordering::AcqRel)
                && let Some(ref dispatch_ctx) = ctx_opt
            {
                dispatch_ctx.dispatch(CodingMsg::WorkspaceFilesWatchTriggered.into());
            }
        });
        if let Ok(mut watcher) = watcher_res
            && watcher
                .watch(&canonical, notify::RecursiveMode::Recursive)
                .is_ok()
        {
            self.workspace_watcher = Some((canonical, watcher));
        }
    }

    fn expand_full_diff_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        const EXPANDED_DIFF_LIMIT: usize = 4 * 1024 * 1024;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = store.shell().active_project_id().get_untracked();
        if project_id.is_empty() {
            return Ok(());
        }
        let parsed_project = ProjectId::new(&project_id).map_err(HarnessError::from)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let unstaged = guard
                    .workspace_git_diff_unstaged_with_limit(&parsed_project, EXPANDED_DIFF_LIMIT)
                    .ok();
                let staged = guard
                    .workspace_git_diff_staged_with_limit(&parsed_project, EXPANDED_DIFF_LIMIT)
                    .ok();
                drop(guard);
                let (files, truncated) = unstaged
                    .map(|d| diff_file_rows_from_result_with_truncated(&d))
                    .unwrap_or_default();
                let (staged_files, staged_truncated) = staged
                    .map(|d| diff_file_rows_from_result_with_truncated(&d))
                    .unwrap_or_default();
                dispatch_ctx.dispatch(
                    CodingMsg::FullDiffLoaded {
                        project_id,
                        files,
                        truncated,
                        staged_files,
                        staged_truncated,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let guard = self.harness_read();
        let unstaged = guard
            .workspace_git_diff_unstaged_with_limit(&parsed_project, EXPANDED_DIFF_LIMIT)
            .map_err(DesktopError::Harness)?;
        let staged = guard
            .workspace_git_diff_staged_with_limit(&parsed_project, EXPANDED_DIFF_LIMIT)
            .map_err(DesktopError::Harness)?;
        drop(guard);
        let (files, truncated) = diff_file_rows_from_result_with_truncated(&unstaged);
        let (staged_files, staged_truncated) = diff_file_rows_from_result_with_truncated(&staged);
        store.tools().diff_files().set(files);
        store.tools().git_diff_truncated().set(truncated);
        store.tools().staged_diff_files().set(staged_files);
        store.tools().staged_diff_truncated().set(staged_truncated);
        store.tools().diff_full_expanded().set(true);
        cx.flush_reactive()?;
        Ok(())
    }

    fn inspect_git_commit_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        hash: &str,
    ) -> Result<(), DesktopError> {
        const COMMIT_PREVIEW_LIMIT: usize = 256 * 1024;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = store.shell().active_project_id().get_untracked();
        if project_id.is_empty() || hash.trim().is_empty() {
            return Ok(());
        }
        let parsed_project = ProjectId::new(&project_id).map_err(HarnessError::from)?;
        let hash_owned = hash.trim().to_owned();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = guard
                    .workspace_git_show_commit(&parsed_project, &hash_owned, COMMIT_PREVIEW_LIMIT)
                    .map_err(|e| e.to_string());
                drop(guard);
                let (content, truncated, error) = match res {
                    Ok((c, trunc)) => (c, trunc, None),
                    Err(e) => (String::new(), false, Some(e)),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::GitCommitInspected {
                        project_id,
                        hash: hash_owned,
                        content,
                        truncated,
                        error,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let (content, truncated) = self.harness_read().workspace_git_show_commit(
            &parsed_project,
            &hash_owned,
            COMMIT_PREVIEW_LIMIT,
        )?;
        store.tools().git_commit_preview_hash().set(hash_owned);
        store.tools().git_commit_preview_text().set(content);
        store.tools().git_commit_preview_truncated().set(truncated);
        cx.flush_reactive()?;
        Ok(())
    }

    fn git_generate_commit_message_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_project_id_parsed(store)?;
        let active_task = store.shell().active_task_id().get_untracked();
        store.tools().git_commit_generating().set(true);
        cx.flush_reactive()?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let prepared = {
                    let guard = harness.read().expect("harness lock poisoned");
                    prepare_commit_message_request(
                        &guard,
                        &project_id,
                        (!active_task.is_empty()).then_some(active_task.as_str()),
                    )
                };
                let result = match prepared {
                    Ok((turn_executor, profile_id, prompt, model_override)) => {
                        execute_commit_message_summary(
                            &turn_executor,
                            &profile_id,
                            &prompt,
                            model_override.as_deref(),
                        )
                    }
                    Err(err) => Err(err),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::GitCommitMessageGenerated {
                        project_id: project_id.as_str().to_owned(),
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let prepared = {
            let guard = self.harness_read();
            prepare_commit_message_request(
                &guard,
                &project_id,
                (!active_task.is_empty()).then_some(active_task.as_str()),
            )
        };
        let result = match prepared {
            Ok((turn_executor, profile_id, prompt, model_override)) => {
                execute_commit_message_summary(
                    &turn_executor,
                    &profile_id,
                    &prompt,
                    model_override.as_deref(),
                )
            }
            Err(err) => Err(err),
        };
        self.handle_coding_message(
            window_id,
            cx,
            context,
            CodingMsg::GitCommitMessageGenerated {
                project_id: project_id.as_str().to_owned(),
                result,
            },
        )
    }

    fn git_push_with_upstream_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let branch = store.tools().git_branch().get_untracked();
        let branch_opt = (!branch.is_empty()).then_some(branch);
        self.run_git_action(
            window_id,
            cx,
            context,
            "success",
            String::from("已推送并关联上游分支"),
            move |h, pid| {
                h.workspace_git_push(pid, None, branch_opt.as_deref(), true)
                    .map(|_| ())
            },
        )
    }

    fn git_resolve_conflict_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        ours: bool,
    ) -> Result<(), DesktopError> {
        let path_owned = path.trim().to_owned();
        if path_owned.is_empty() {
            return Ok(());
        }
        let side = if ours {
            GitConflictSide::Ours
        } else {
            GitConflictSide::Theirs
        };
        let side_label = if ours {
            "当前 (Ours)"
        } else {
            "传入 (Theirs)"
        };
        let msg = format!("已使用{side_label}解决冲突：{path_owned}");
        self.run_git_action(window_id, cx, context, "success", msg, move |h, pid| {
            h.workspace_git_resolve_conflict(pid, &path_owned, side)
                .map(|_| ())
        })
    }

    fn git_merge_abort_with_ctx(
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
            String::from("已中止合并"),
            move |h, pid| h.workspace_git_merge_abort(pid).map(|_| ()),
        )
    }

    fn git_rebase_continue_with_ctx(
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
            String::from("已继续变基"),
            move |h, pid| h.workspace_git_rebase_continue(pid).map(|_| ()),
        )
    }

    fn git_delete_branch_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        branch: &str,
        force: bool,
    ) -> Result<(), DesktopError> {
        let branch_owned = branch.trim().to_owned();
        if branch_owned.is_empty() {
            return Ok(());
        }
        let msg = format!("已删除分支：{branch_owned}");
        self.run_git_action(window_id, cx, context, "info", msg, move |h, pid| {
            h.workspace_git_branch_delete(pid, &branch_owned, force)
                .map(|_| ())
        })
    }

    fn git_checkout_remote_branch_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        remote_ref: &str,
    ) -> Result<(), DesktopError> {
        let trimmed = remote_ref.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(());
        }
        let local_name = trimmed
            .split_once('/')
            .map(|(_, b)| b)
            .unwrap_or(trimmed.as_str())
            .to_owned();
        let msg = format!("已检出远端分支：{local_name}");
        self.run_git_action(window_id, cx, context, "success", msg, move |h, pid| {
            h.workspace_git_checkout_branch(pid, &local_name, false)
                .map(|_| ())
        })
    }

    fn git_stash_show_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_project_id_parsed(store)?;
        let stash_ref = index
            .map(|i| format!("stash@{{{i}}}"))
            .unwrap_or_else(|| String::from("stash@{0}"));
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                match guard.workspace_git_stash_show(&project_id, index, 256 * 1024) {
                    Ok(diff) => {
                        let (files, capped) = diff_file_rows_from_result_with_truncated(&diff);
                        dispatch_ctx.dispatch(
                            CodingMsg::GitStashPreviewLoaded {
                                project_id: project_id.as_str().to_owned(),
                                stash_ref,
                                files,
                                truncated: diff.truncated || capped,
                                error: None,
                            }
                            .into(),
                        );
                    }
                    Err(err) => {
                        dispatch_ctx.dispatch(
                            CodingMsg::GitStashPreviewLoaded {
                                project_id: project_id.as_str().to_owned(),
                                stash_ref,
                                files: Vec::new(),
                                truncated: false,
                                error: Some(err.to_string()),
                            }
                            .into(),
                        );
                    }
                }
            });
            return Ok(());
        }
        let diff = self
            .harness_read()
            .workspace_git_stash_show(&project_id, index, 256 * 1024)?;
        let (files, capped) = diff_file_rows_from_result_with_truncated(&diff);
        store.tools().git_stash_preview_ref().set(stash_ref);
        store.tools().git_stash_preview_files().set(files);
        store
            .tools()
            .git_stash_preview_truncated()
            .set(diff.truncated || capped);
        cx.flush_reactive()?;
        Ok(())
    }

    fn confirm_git_inline_action_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let kind = store.tools().pending_git_confirm_kind().get_untracked();
        let target = store.tools().pending_git_confirm_target().get_untracked();
        store.tools().pending_git_confirm_kind().set(String::new());
        store
            .tools()
            .pending_git_confirm_target()
            .set(String::new());
        cx.flush_reactive()?;
        match kind.as_str() {
            "delete_branch" => {
                self.git_delete_branch_with_ctx(window_id, cx, context, &target, false)
            }
            "force_delete_branch" => {
                self.git_delete_branch_with_ctx(window_id, cx, context, &target, true)
            }
            "drop_stash" => {
                let idx = target.parse::<usize>().ok();
                self.git_stash_drop_with_ctx(window_id, cx, context, idx)
            }
            "remove_worktree" => self.git_worktree_remove_with_ctx(window_id, cx, context, &target),
            "merge_abort" => self.git_merge_abort_with_ctx(window_id, cx, context),
            _ => Ok(()),
        }
    }
}

fn is_workspace_image_file(rel_path: &str) -> bool {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico"
    )
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn compute_workspace_file_mtime_and_hash(
    root: &Path,
    rel_path: &str,
) -> Result<(u128, u64), String> {
    let sandbox = WorkspaceSandbox::new(root).map_err(|e| e.to_string())?;
    let target = sandbox
        .resolve_existing(rel_path)
        .map_err(|e| e.to_string())?;
    let meta = std::fs::metadata(&target).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Ok((0, 0));
    }
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut file = std::fs::File::open(&target).map_err(|e| e.to_string())?;
    let mut buf = Vec::with_capacity(64 * 1024);
    file.by_ref()
        .take(512 * 1024 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    Ok((mtime_nanos, fnv1a64(&buf)))
}

fn read_workspace_image_payload(
    root: &Path,
    rel_path: &str,
) -> Result<(u128, u64, u32, u32, Vec<u8>), String> {
    const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
    let sandbox =
        WorkspaceSandbox::new(root).map_err(|_| format!("不允许访问工作区外路径: {rel_path}"))?;
    let target = sandbox
        .resolve_existing(rel_path)
        .map_err(|_| format!("不允许访问工作区外路径: {rel_path}"))?;
    let meta = std::fs::metadata(&target).map_err(|e| format!("无法读取图片 {rel_path}: {e}"))?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let bytes = std::fs::read(&target).map_err(|e| format!("读取图片失败 {rel_path}: {e}"))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("图片体积超过 10 MiB 限制: {rel_path}"));
    }
    let content_hash = fnv1a64(&bytes);
    let img =
        image::load_from_memory(&bytes).map_err(|e| format!("图片解码失败 {rel_path}: {e}"))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok((mtime_nanos, content_hash, width, height, rgba.into_raw()))
}

fn describe_lsp_status(
    lsp_manager: &lilia_harness::LspManager,
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
) -> String {
    let Ok(resolved) = sandbox.resolve_existing(rel_path) else {
        return String::from("语言服务：未配置");
    };
    let Some(cfg) = lsp_manager.config_for_path(&resolved) else {
        return String::from("语言服务：未配置");
    };
    if !cfg.enabled {
        return format!("语言服务：已禁用 ({})", cfg.language_id);
    }
    if lsp_manager.has_active_client_for_path(sandbox, rel_path) {
        format!("语言服务：已连接 ({})", cfg.language_id)
    } else {
        format!("语言服务：就绪 ({})", cfg.language_id)
    }
}

fn lsp_location_to_row(root: &Path, loc: lilia_harness::LspLocation) -> LspLocationRow {
    let raw_path = loc.path.unwrap_or_else(|| loc.uri.clone());
    let norm_root = root.to_string_lossy().replace('\\', "/");
    let norm_raw = raw_path.replace('\\', "/");
    let rel_or_raw = norm_raw
        .strip_prefix(&norm_root)
        .map(|s| s.trim_start_matches('/').to_owned())
        .unwrap_or(norm_raw);
    let line = loc.range.start.line;
    let character = loc.range.start.character;
    let preview = format!("{rel_or_raw}:{}:{}", line + 1, character + 1);
    LspLocationRow {
        path: rel_or_raw,
        line,
        character,
        preview,
    }
}

fn load_git_stash_rows(
    harness: &LiliaHarnessRuntime,
    project_id: &ProjectId,
) -> Result<Vec<GitStashEntryRow>, String> {
    harness
        .workspace_git_stash_list(project_id)
        .map(|items| {
            items
                .into_iter()
                .map(|entry| GitStashEntryRow {
                    index: entry.index,
                    reference: entry.reference,
                    branch: entry.branch.unwrap_or_default(),
                    message: entry.message,
                })
                .collect()
        })
        .map_err(|err| err.to_string())
}

fn load_git_worktree_rows(
    harness: &LiliaHarnessRuntime,
    project_id: &ProjectId,
) -> Result<Vec<GitWorktreeRow>, String> {
    harness
        .workspace_git_worktree_list(project_id)
        .map(|items| {
            items
                .into_iter()
                .map(|wt| GitWorktreeRow {
                    path: wt.path,
                    branch: wt.branch.unwrap_or_default(),
                    head: wt.head.unwrap_or_default(),
                    is_bare: wt.is_bare,
                    is_detached: wt.is_detached,
                    is_locked: wt.is_locked,
                    is_prunable: wt.is_prunable,
                })
                .collect()
        })
        .map_err(|err| err.to_string())
}

fn prepare_commit_message_request(
    harness: &LiliaHarnessRuntime,
    project_id: &ProjectId,
    task_id: Option<&str>,
) -> Result<
    (
        lilia_harness::LiliaTurnExecutor,
        String,
        String,
        Option<String>,
    ),
    String,
> {
    let staged = harness
        .workspace_git_diff_staged(project_id)
        .map_err(|e| e.to_string())?;
    let diff = if !staged.files.is_empty() {
        staged
    } else {
        harness
            .workspace_git_diff_unstaged(project_id)
            .map_err(|e| e.to_string())?
    };
    if diff.files.is_empty() {
        return Err(String::from("当前没有可用于生成提交说明的改动差异"));
    }
    let diff_snippet = format_diff_for_commit_prompt(&diff);
    let prompt = format!(
        "请根据以下 Git diff 生成一条简洁、准确的提交说明（仅输出最终提交说明文本，不要包含代码块标记或额外解释；第一行为简短主题句，如有必要可空一行附简明要点）：\n\n{diff_snippet}"
    );
    let profile_id = harness.active_profile_spec().profile_id.clone();
    let model_override = task_id
        .and_then(|tid| TaskId::new(tid).ok())
        .and_then(|tid| harness.task_model_override(&tid));
    Ok((harness.turn_executor(), profile_id, prompt, model_override))
}

fn execute_commit_message_summary(
    turn_executor: &lilia_harness::LiliaTurnExecutor,
    profile_id: &str,
    prompt: &str,
    model_override: Option<&str>,
) -> Result<String, String> {
    let raw = turn_executor
        .summarize_messages_with_model_override(profile_id, prompt, model_override)
        .map_err(|e| e.to_string())?;
    let cleaned = raw
        .trim()
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim()
        .to_owned();
    if cleaned.is_empty() {
        return Err(String::from("模型未返回有效的提交说明"));
    }
    Ok(cleaned)
}

fn format_diff_for_commit_prompt(diff: &GitDiffResult) -> String {
    const MAX_PROMPT_CHARS: usize = 6000;
    let mut out = String::new();
    for file in &diff.files {
        out.push_str(&format!("--- {}\n", file.path));
        for hunk in &file.hunks {
            out.push_str(&format!("{}\n", hunk.header));
            for line in &hunk.lines {
                match line {
                    lilia_harness::DiffLine::Context(t) => out.push_str(&format!(" {t}\n")),
                    lilia_harness::DiffLine::Added(t) => out.push_str(&format!("+{t}\n")),
                    lilia_harness::DiffLine::Removed(t) => out.push_str(&format!("-{t}\n")),
                }
                if out.len() >= MAX_PROMPT_CHARS {
                    out.push_str("\n...(diff truncated)\n");
                    return out;
                }
            }
        }
    }
    out
}

fn reveal_path_in_system_file_manager(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        if path.is_dir() {
            cmd.arg(path);
        } else {
            cmd.arg(format!("/select,{}", path.display()));
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开资源管理器: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        if path.is_dir() {
            cmd.arg(path);
        } else {
            cmd.arg("-R").arg(path);
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开 Finder: {e}"))
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let target = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开文件管理器: {e}"))
    }
}

fn format_git_transfer_toast(op: &str, summary: &str) -> String {
    let verb = match op {
        "fetch" => "拉取远端索引",
        "pull" => "拉取并合并",
        "push" => "推送至远端",
        _ => op,
    };
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        format!("{verb}完成")
    } else {
        format!("{verb}完成：{trimmed}")
    }
}

fn run_workspace_content_search(
    root: &Path,
    query: &str,
    offset: usize,
    page_size: usize,
    case_sensitive: bool,
    use_regex: bool,
    file_glob: &str,
) -> (Vec<WorkspaceSearchHitRow>, bool, usize, Option<String>) {
    let sandbox = match WorkspaceSandbox::new(root) {
        Ok(sb) => sb,
        Err(err) => return (Vec::new(), false, 0, Some(err.to_string())),
    };
    let trimmed_glob = file_glob.trim();
    let options = WorkspaceSearchOptions {
        path: None,
        query,
        case_sensitive,
        use_regex,
        max_matches: offset.saturating_add(page_size).saturating_add(1),
        max_file_bytes: WORKSPACE_SEARCH_MAX_FILE_BYTES,
        context_lines: 1,
        file_glob: (!trimmed_glob.is_empty()).then_some(trimmed_glob),
    };
    match sandbox.search_text_detailed(options) {
        Ok(res) => {
            let has_more = res.matches.len() > offset.saturating_add(page_size) || res.truncated;
            let skipped = res.skipped_files.len();
            let hits = res
                .matches
                .into_iter()
                .skip(offset)
                .take(page_size)
                .map(|m| {
                    let mut context_parts = Vec::new();
                    for line in m.before_context {
                        let t = line.text.trim();
                        if !t.is_empty() {
                            context_parts.push(t.to_owned());
                        }
                    }
                    for line in m.after_context {
                        let t = line.text.trim();
                        if !t.is_empty() {
                            context_parts.push(t.to_owned());
                        }
                    }
                    WorkspaceSearchHitRow {
                        id: format!("{}:{}:{}", m.path, m.line, m.column),
                        path: m.path,
                        line: m.line as u32,
                        column: m.column as u32,
                        text: m.text,
                        context_preview: context_parts.join(" | "),
                    }
                })
                .collect();
            (hits, has_more, skipped, None)
        }
        Err(err) => (Vec::new(), false, 0, Some(err.to_string())),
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

pub(super) const MAX_WORKSPACE_FILE_ENTRIES: usize = 5000;

pub(super) fn ensure_dir_in_workspace_entries(
    entries: &mut Vec<WorkspaceFileEntryRow>,
    rel_dir: &str,
) -> bool {
    let trimmed = rel_dir.trim().trim_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    let mut changed = false;
    let mut cur = String::new();
    for (depth, seg) in trimmed.split('/').filter(|s| !s.is_empty()).enumerate() {
        let parent = cur.clone();
        if !cur.is_empty() {
            cur.push('/');
        }
        cur.push_str(seg);
        if !entries.iter().any(|e| e.path == cur) {
            entries.push(WorkspaceFileEntryRow {
                path: cur.clone(),
                name: seg.to_owned(),
                parent_path: parent,
                is_dir: true,
                depth,
            });
            changed = true;
        }
    }
    changed
}

pub(super) fn collect_workspace_files(root: &Path) -> Vec<WorkspaceFileEntryRow> {
    collect_workspace_files_with_truncated(root).0
}

pub(super) fn collect_workspace_files_with_truncated(
    root: &Path,
) -> (Vec<WorkspaceFileEntryRow>, bool) {
    const MAX_DEPTH: usize = 12;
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

    if let Ok(sandbox) = WorkspaceSandbox::new(root)
        && let Ok(raw_files) = sandbox.collect_workspace_files()
    {
        let mut children_map: std::collections::BTreeMap<String, Vec<(bool, String, String)>> =
            std::collections::BTreeMap::new();
        let mut seen_paths: std::collections::HashSet<String> = std::collections::HashSet::new();

        for file_path in raw_files {
            let Ok(rel_path) = sandbox.relative_path(&file_path) else {
                continue;
            };
            let segments: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
            if segments.is_empty() || segments.len().saturating_sub(1) > MAX_DEPTH {
                continue;
            }
            let mut parent = String::new();
            for (idx, seg) in segments.iter().enumerate() {
                let is_dir = idx + 1 < segments.len();
                let full_path = if parent.is_empty() {
                    (*seg).to_owned()
                } else {
                    format!("{parent}/{seg}")
                };
                if seen_paths.insert(full_path.clone()) {
                    children_map.entry(parent.clone()).or_default().push((
                        is_dir,
                        (*seg).to_owned(),
                        full_path.clone(),
                    ));
                }
                parent = full_path;
            }
        }

        fn emit_sorted_tree(
            parent: &str,
            depth: usize,
            children_map: &mut std::collections::BTreeMap<String, Vec<(bool, String, String)>>,
            out: &mut Vec<WorkspaceFileEntryRow>,
            truncated: &mut bool,
        ) {
            if depth > MAX_DEPTH {
                return;
            }
            let Some(mut children) = children_map.remove(parent) else {
                return;
            };
            children.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
                    .then_with(|| a.1.cmp(&b.1))
            });
            for (is_dir, name, rel_path) in children {
                if out.len() >= MAX_WORKSPACE_FILE_ENTRIES {
                    *truncated = true;
                    break;
                }
                out.push(WorkspaceFileEntryRow {
                    path: rel_path.clone(),
                    name,
                    parent_path: parent.to_owned(),
                    is_dir,
                    depth,
                });
                if is_dir && depth < MAX_DEPTH {
                    emit_sorted_tree(&rel_path, depth + 1, children_map, out, truncated);
                }
            }
        }

        let mut entries = Vec::new();
        let mut truncated = false;
        emit_sorted_tree("", 0, &mut children_map, &mut entries, &mut truncated);
        return (entries, truncated);
    }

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
        .workspace_git_status_detailed(project_id)
        .map_err(|err| err.to_string())?;
    let diff = harness
        .workspace_git_diff_unstaged(project_id)
        .map_err(|err| err.to_string())?;
    let summary = git_detailed_status_summary_text(&snapshot);
    let branch = snapshot.branch.clone().unwrap_or_default();
    let upstream = snapshot.upstream.clone();
    let ahead = snapshot.ahead;
    let behind = snapshot.behind;
    let conflicts: Vec<GitConflictEntryRow> = snapshot
        .unmerged
        .iter()
        .map(|entry| GitConflictEntryRow {
            path: entry.path.clone(),
            status: entry.status.clone(),
        })
        .collect();
    let branch_details: Vec<GitBranchDetailRow> = if snapshot.is_git_repo {
        harness
            .workspace_git_list_branch_details(project_id)
            .map(|list| {
                list.into_iter()
                    .map(|detail| GitBranchDetailRow {
                        name: detail.name,
                        is_current: detail.is_current,
                        upstream: detail.upstream.unwrap_or_default(),
                        ahead: detail.ahead,
                        behind: detail.behind,
                        gone: detail.gone,
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let branches: Vec<String> = if !branch_details.is_empty() {
        branch_details.iter().map(|b| b.name.clone()).collect()
    } else if snapshot.is_git_repo {
        harness
            .workspace_git_list_branches(project_id)
            .map(|list| list.into_iter().map(|info| info.name).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let remote_branches: Vec<GitRemoteBranchRow> = if snapshot.is_git_repo {
        harness
            .workspace_git_list_remote_branches(project_id, None)
            .map(|list| {
                list.into_iter()
                    .map(|rb| GitRemoteBranchRow {
                        name: rb.name,
                        remote: rb.remote,
                        branch: rb.branch,
                        commit: rb.commit,
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let (entries, entries_capped) =
        git_detailed_status_entries_from_snapshot_with_truncated(&snapshot);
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
        upstream,
        ahead,
        behind,
        conflicts,
        branch_details,
        remote_branches,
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
        rows.extend(lsp_file_diagnostics_to_rows(file));
        if rows.len() >= 200 {
            rows.truncate(200);
            return Some(rows);
        }
    }
    Some(rows)
}

pub(super) fn lsp_file_diagnostics_to_rows(
    file: lilia_harness::LspFileDiagnostics,
) -> Vec<LspDiagnosticRow> {
    let path_label = file.path.unwrap_or_else(|| file.uri.clone());
    file.diagnostics
        .into_iter()
        .take(200)
        .map(|diag| {
            let severity = match diag.severity {
                Some(1) => String::from("错误"),
                Some(2) => String::from("警告"),
                Some(3) => String::from("提示"),
                _ => String::from("建议"),
            };
            LspDiagnosticRow {
                path: path_label.clone(),
                line: diag.range.start.line.saturating_add(1),
                character: diag.range.start.character.saturating_add(1),
                end_line: diag.range.end.line.saturating_add(1),
                end_character: diag.range.end.character.saturating_add(1),
                severity,
                message: diag.message,
            }
        })
        .collect()
}

fn compute_file_outline_rows(rel_path: &str, content: &str) -> Vec<FileOutlineRow> {
    lilia_harness::extract_file_outline(rel_path, content)
        .into_iter()
        .take(32)
        .map(|entry| FileOutlineRow {
            name: entry.name,
            kind: format!("{:?}", entry.kind),
            line: entry.line.max(1) as u32,
        })
        .collect()
}

fn lsp_completion_kind_label(kind: Option<u32>) -> String {
    match kind {
        Some(2 | 3) => String::from("函数"),
        Some(5 | 6) => String::from("变量"),
        Some(7 | 22 | 23) => String::from("类型"),
        Some(8) => String::from("接口"),
        Some(9) => String::from("模块"),
        Some(10) => String::from("属性"),
        Some(13 | 20) => String::from("枚举"),
        Some(14) => String::from("关键字"),
        _ => String::from("补全"),
    }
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
