mod files;
mod git;
mod lsp;
mod review;
mod tree_controller;

use std::io::Read;
use std::path::{Path, PathBuf};

use lilia_contracts::ConversationWorkspace;
use lilia_harness::{
    ConversationId, GitConflictSide, GitDiffResult, HarnessError, LiliaHarnessRuntime, Project,
    ShownHunk, SubagentNode, WorkspaceRef, WorkspaceSandbox, WorkspaceSearchOptions,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::messages::{
    CodingMsg, DesktopMessage, GitRefreshPayload, PendingConfirmAction, ShellMsg,
};
use crate::store::{
    ChangesStoreStoreFields, DiffFileRow, FileOutlineRow, FilesStoreStoreFields,
    GitBranchDetailRow, GitConflictEntryRow, GitLogEntryRow, GitRemoteBranchRow, GitStashEntryRow,
    GitStatusEntryRow, GitStoreStoreFields, GitWorktreeRow, LspCompletionOptionRow,
    LspDiagnosticRow, LspLocationRow, OpenFileTab, ShellStoreStoreFields, StashedProjectTabs,
    SubagentsStoreStoreFields, ToolsStoreStoreFields, WORKSPACE_SEARCH_MAX_FILE_BYTES,
    WORKSPACE_SEARCH_PAGE_SIZE, WorkbenchStore, WorkbenchStoreStoreFields, WorkspaceFileEntryRow,
    WorkspaceSearchHitRow, diff_file_rows_from_result_with_truncated,
    extract_subagent_role_from_summary, git_detailed_status_entries_from_snapshot_with_truncated,
    git_detailed_status_summary_text, parse_unified_diff_to_rows, trajectory_rows_from_view,
};

use super::file_dialog::FileDialogPurpose;
use super::{DesktopError, LiliaDesktopApp};
use crate::store::active_workspace_id;

pub(in crate::app) use files::reveal_path_in_system_file_manager;
pub(super) use files::{
    MAX_WORKSPACE_FILE_ENTRIES, collect_workspace_files, project_workspace_root,
};
pub(super) use git::{GitTarget, Lanes, compute_git_refresh_payload, repository_dir};
pub(super) use lsp::{
    collect_lsp_diagnostic_rows, compute_file_outline_rows, describe_lsp_status,
    lsp_file_diagnostics_to_rows,
};
pub(super) use tree_controller::{
    WorkspaceTreeController, affected_dirs_for_paths, build_root_tree_snapshot_sync,
};

impl LiliaDesktopApp {
    pub(in crate::app) fn handle_coding_message(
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
            CodingMsg::SetChangeView(view) => self.set_change_view(window_id, cx, context, view),
            CodingMsg::OpenTurnChanges { turn_id } => {
                self.open_turn_changes(window_id, cx, &turn_id)
            }
            CodingMsg::RefreshConversationChanges => {
                self.refresh_conversation_changes(window_id, cx, context)
            }
            CodingMsg::ConversationChangesLoaded {
                conversation_id,
                view,
                result,
                located,
            } => {
                self.show_conversation_changes(window_id, &conversation_id, view, result, &located);
                cx.flush_reactive()?;
                Ok(())
            }
            CodingMsg::ShowFullChange(path) => self.update_changes(window_id, cx, |store| {
                store.tools().changes().full_path().set(path)
            }),
            CodingMsg::EditReviewComment(comment) => {
                // Whatever was being written stays as a comment.
                self.save_review_comment(window_id, cx)?;
                self.update_changes(window_id, cx, |store| {
                    let changes = store.tools().changes();
                    changes.draft_body().set(comment.body.clone());
                    changes.editing().set(Some(comment));
                })
            }
            CodingMsg::CancelReviewComment => self.update_changes(window_id, cx, |store| {
                store.tools().changes().editing().set(None)
            }),
            CodingMsg::SaveReviewComment => self.save_review_comment(window_id, cx),
            CodingMsg::DeleteReviewComment(id) => self.delete_review_comment(window_id, cx, &id),
            CodingMsg::SendReviewComments => self.send_review_comments(window_id, cx, context),
            CodingMsg::ToggleConversationCommit => self.update_changes(window_id, cx, |store| {
                let changes = store.tools().changes();
                let open = !changes.commit_open().get_untracked();
                changes.commit_excluded().set(Default::default());
                changes.commit_open().set(open);
            }),
            CodingMsg::ToggleCommitFile(path) => self.update_changes(window_id, cx, |store| {
                let changes = store.tools().changes();
                let mut excluded = changes.commit_excluded().get_untracked();
                if !excluded.remove(&path) {
                    excluded.insert(path);
                }
                changes.commit_excluded().set(excluded);
            }),
            CodingMsg::CommitConversationFiles => {
                self.commit_conversation_files(window_id, cx, context)
            }
            CodingMsg::RefreshDiff => self.refresh_diff_with_ctx(window_id, cx, context),
            CodingMsg::MarkWorkspaceFileDirty => self.mark_workspace_file_dirty(window_id, cx),
            CodingMsg::ReplaceSelectedFileContent(content) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .files()
                        .selected_file_content()
                        .set(content);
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
                if active_workspace_id(store) == project_id {
                    store.tools().git().untracked_preview_path().set(rel_path);
                    store.tools().git().untracked_preview_lines().set(lines);
                    store
                        .tools()
                        .git()
                        .untracked_preview_binary()
                        .set(is_binary);
                    store
                        .tools()
                        .git()
                        .untracked_preview_truncated()
                        .set(truncated);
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
                    .map(|s| {
                        s.store
                            .tools()
                            .git()
                            .draft_new_branch_name()
                            .get_untracked()
                    })
                    .unwrap_or_default();
                self.git_checkout_branch_with_ctx(window_id, cx, context, &name, true)
            }
            CodingMsg::SelectWorkspaceDir(path) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .files()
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
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        store
                            .tools()
                            .files()
                            .draft_new_dir_path()
                            .set(String::new());
                        store.tools().files().new_dir_form_open().set(false);
                        if active_workspace_id(store) == project_id {
                            let changed = affected_dirs_for_paths(&[rel_path.as_str()]);
                            self.invalidate_workspace_tree_dirs(
                                window_id,
                                cx,
                                context,
                                Some(changed),
                                true,
                            )?;
                            store
                                .tools()
                                .files()
                                .selected_dir_path()
                                .set(rel_path.clone());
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
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        store
                            .tools()
                            .files()
                            .rename_path_target()
                            .set(String::new());
                        store.tools().files().draft_rename_path().set(String::new());
                        if active_workspace_id(store) == project_id {
                            Self::update_paths_after_rename(store, &from_rel, &to_rel, is_dir);
                            if is_dir {
                                self.prune_workspace_tree_prefix(window_id, &from_rel);
                            }
                            let changed =
                                affected_dirs_for_paths(&[from_rel.as_str(), to_rel.as_str()]);
                            self.invalidate_workspace_tree_dirs(
                                window_id,
                                cx,
                                context,
                                Some(changed),
                                true,
                            )?;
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
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        if active_workspace_id(store) == project_id {
                            Self::clear_paths_under_deleted_dir(store, &rel_path);
                            self.prune_workspace_tree_prefix(window_id, &rel_path);
                            let changed = affected_dirs_for_paths(&[rel_path.as_str()]);
                            self.invalidate_workspace_tree_dirs(
                                window_id,
                                cx,
                                context,
                                Some(changed),
                                true,
                            )?;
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
                        .subagents()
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
            CodingMsg::WorkspaceFilesLoaded {
                generation,
                project_id,
                files,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                if generation != self.workspace_tree.generation {
                    return Ok(());
                }
                let store = session.store;
                if active_workspace_id(store) == project_id {
                    let truncated = files.len() >= MAX_WORKSPACE_FILE_ENTRIES;
                    if store
                        .tools()
                        .files()
                        .workspace_files_truncated()
                        .get_untracked()
                        != truncated
                    {
                        store
                            .tools()
                            .files()
                            .workspace_files_truncated()
                            .set(truncated);
                    }
                    let changed = store
                        .tools()
                        .files()
                        .workspace_files()
                        .with(|cur| *cur != files);
                    if changed {
                        store.tools().files().workspace_files().set(files);
                    }
                }
                cx.flush_reactive()?;
                Ok(())
            }
            CodingMsg::WorkspaceTreeDirsLoaded {
                generation,
                project_id,
                dirs,
            } => {
                self.handle_workspace_tree_dirs_loaded(window_id, cx, generation, project_id, dirs)
            }
            CodingMsg::WorkspaceTreeFilterLoaded {
                generation,
                project_id,
                query,
                entries,
                truncated,
            } => self.handle_workspace_tree_filter_loaded(
                window_id,
                cx,
                tree_controller::WorkspaceTreeFilterResult {
                    generation,
                    project_id,
                    query,
                    entries,
                    truncated,
                },
            ),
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
                if active_workspace_id(store) == project_id {
                    let (mtime_nanos, content_hash) =
                        self.read_workspace_file_mtime_and_hash(store, &rel_path);
                    let mut tabs = store.tools().files().open_files().get_untracked();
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
                        store.tools().files().open_files().set(tabs);
                    }
                    if store.tools().files().selected_file_path().get_untracked() == rel_path {
                        if !store.tools().files().selected_file_dirty().get_untracked() {
                            if store
                                .tools()
                                .files()
                                .selected_file_content()
                                .get_untracked()
                                != content
                            {
                                store.tools().files().selected_file_content().set(content);
                            }
                            store
                                .tools()
                                .files()
                                .selected_file_truncated()
                                .set(truncated);
                            store.tools().files().selected_file_readonly().set(readonly);
                            store.tools().files().selected_file_language().set(language);
                            store
                                .tools()
                                .files()
                                .selected_file_disk_conflict()
                                .set(false);
                        } else if content_hash != 0 {
                            let is_conflict = store
                                .tools()
                                .files()
                                .open_files()
                                .get_untracked()
                                .iter()
                                .find(|t| t.path == rel_path)
                                .is_some_and(|t| t.conflict_detected);
                            if is_conflict {
                                store
                                    .tools()
                                    .files()
                                    .selected_file_disk_conflict()
                                    .set(true);
                            }
                        }
                    }
                    if let Some(rows) = diagnostics
                        && store.tools().files().lsp_diagnostics().get_untracked() != rows
                    {
                        store.tools().files().lsp_diagnostics().set(rows);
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
                if active_workspace_id(store) == project_id {
                    Self::sync_active_tab_into_open_files(store);
                    let (mtime_nanos, content_hash) =
                        self.read_workspace_file_mtime_and_hash(store, &rel_path);
                    let mut tabs = store.tools().files().open_files().get_untracked();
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
                    store.tools().files().open_files().set(tabs);
                    store
                        .tools()
                        .files()
                        .open_files_project_id()
                        .set(project_id.clone());
                    store.tools().files().selected_file_path().set(rel_path);
                    store.tools().files().selected_file_content().set(content);
                    store
                        .tools()
                        .files()
                        .selected_file_truncated()
                        .set(truncated);
                    store.tools().files().selected_file_dirty().set(false);
                    store.tools().files().selected_file_readonly().set(readonly);
                    store.tools().files().selected_file_language().set(language);
                    store.tools().files().selected_file_outline().set(outline);
                    store
                        .tools()
                        .files()
                        .lsp_completions_path()
                        .set(String::new());
                    store.tools().files().lsp_completions().set(Vec::new());
                    store.tools().files().selected_file_is_image().set(false);
                    store
                        .tools()
                        .files()
                        .selected_file_image_slot()
                        .set(String::new());
                    store.tools().files().selected_file_image_size().set(None);
                    store
                        .tools()
                        .files()
                        .selected_file_disk_conflict()
                        .set(false);
                    store
                        .tools()
                        .files()
                        .lsp_hover_location()
                        .set(String::new());
                    store
                        .tools()
                        .files()
                        .lsp_hover_contents()
                        .set(String::new());
                    if let Some(rows) = diagnostics
                        && store.tools().files().lsp_diagnostics().get_untracked() != rows
                    {
                        store.tools().files().lsp_diagnostics().set(rows);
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
                        if active_workspace_id(store) == project_id {
                            let (mtime_nanos, content_hash) =
                                self.read_workspace_file_mtime_and_hash(store, &rel_path);
                            let mut tabs = store.tools().files().open_files().get_untracked();
                            if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
                                if store.tools().files().selected_file_path().get_untracked()
                                    == rel_path
                                {
                                    tab.content = store
                                        .tools()
                                        .files()
                                        .selected_file_content()
                                        .get_untracked();
                                }
                                tab.dirty = false;
                                tab.conflict_detected = false;
                                tab.conflict_disk_content.clear();
                                tab.disk_mtime_nanos = mtime_nanos;
                                tab.disk_hash = content_hash;
                                store.tools().files().open_files().set(tabs);
                            }
                            if store.tools().files().selected_file_path().get_untracked()
                                == rel_path
                            {
                                store.tools().files().selected_file_dirty().set(false);
                                store
                                    .tools()
                                    .files()
                                    .selected_file_disk_conflict()
                                    .set(false);
                            }
                            if let Some(rows) = diagnostics
                                && store.tools().files().lsp_diagnostics().get_untracked() != rows
                            {
                                store.tools().files().lsp_diagnostics().set(rows);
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
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        store
                            .tools()
                            .files()
                            .draft_new_file_path()
                            .set(String::new());
                        store.tools().files().new_file_form_open().set(false);
                        if active_workspace_id(store) == project_id {
                            let changed = affected_dirs_for_paths(&[rel_path.as_str()]);
                            self.invalidate_workspace_tree_dirs(
                                window_id,
                                cx,
                                context,
                                Some(changed),
                                true,
                            )?;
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
                result,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                match result {
                    Ok(()) => {
                        if active_workspace_id(store) == project_id {
                            Self::remove_tab_from_open_files(store, &rel_path);
                            let changed = affected_dirs_for_paths(&[rel_path.as_str()]);
                            self.invalidate_workspace_tree_dirs(
                                window_id,
                                cx,
                                context,
                                Some(changed),
                                true,
                            )?;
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
                if active_workspace_id(store) == project_id {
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
                if active_workspace_id(store) == project_id {
                    match git {
                        Ok(payload) => {
                            if toast_tone == "success"
                                && store.tools().git().new_branch_form_open().get_untracked()
                                && !store
                                    .tools()
                                    .git()
                                    .draft_new_branch_name()
                                    .get_untracked()
                                    .trim()
                                    .is_empty()
                                && payload.branch
                                    == store
                                        .tools()
                                        .git()
                                        .draft_new_branch_name()
                                        .get_untracked()
                                        .trim()
                            {
                                store
                                    .tools()
                                    .git()
                                    .draft_new_branch_name()
                                    .set(String::new());
                                store.tools().git().new_branch_form_open().set(false);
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
                message,
                toast_tone,
                toast_msg,
                git,
            } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                let store = session.store;
                let draft = store.tools().git().draft_commit_message();
                if draft.get_untracked().trim() == message {
                    draft.set(String::new());
                }
                store.tools().git().git_commit_amend().set(false);
                store.tools().changes().commit_open().set(false);
                if active_workspace_id(store) == project_id {
                    match git {
                        Ok(payload) => Self::apply_git_payload(store, *payload),
                        Err(err) => Self::clear_git_state(store, err),
                    }
                }
                self.show_toast(store, toast_tone, toast_msg);
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                self.refresh_conversation_changes(window_id, cx, context)
            }
            CodingMsg::SetFilesSidebarMode(mode) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .files()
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
                    .map(|s| {
                        s.store
                            .tools()
                            .files()
                            .workspace_search_query()
                            .get_untracked()
                    })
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
                store.tools().files().workspace_search_loading().set(false);
                if store
                    .tools()
                    .files()
                    .workspace_search_query()
                    .get_untracked()
                    == query
                {
                    store.tools().files().workspace_search_offset().set(offset);
                    store.tools().files().workspace_search_hits().set(hits);
                    store
                        .tools()
                        .files()
                        .workspace_search_has_more()
                        .set(has_more);
                    store
                        .tools()
                        .files()
                        .workspace_search_skipped_files()
                        .set(skipped_files);
                    store
                        .tools()
                        .files()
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
                session
                    .store
                    .tools()
                    .git()
                    .diff_subtab()
                    .set(subtab.to_owned());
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
                if active_workspace_id(store) == project_id {
                    match result {
                        Ok(rows) => store.tools().git().git_stashes().set(rows),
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
                if active_workspace_id(store) == project_id {
                    match result {
                        Ok(rows) => store.tools().git().git_log_entries().set(rows),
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
                if active_workspace_id(store) == project_id {
                    match result {
                        Ok(rows) => store.tools().git().git_worktrees().set(rows),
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
                        store
                            .tools()
                            .subagents()
                            .subagent_worktree_diff_id()
                            .set(subagent_id);
                        store
                            .tools()
                            .subagents()
                            .subagent_worktree_diff_title()
                            .set(summary_header);
                        store
                            .tools()
                            .subagents()
                            .subagent_worktree_diff_text()
                            .set(diff.diff);
                        store
                            .tools()
                            .subagents()
                            .subagent_worktree_diff_files()
                            .set(diff_rows);
                        store
                            .tools()
                            .subagents()
                            .subagent_worktree_diff_truncated()
                            .set(diff.truncated || capped);
                        store
                            .tools()
                            .subagents()
                            .subagent_worktree_diff_open()
                            .set(false);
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
                        .subagents()
                        .subagent_worktree_diff_open()
                        .set(false);
                    session
                        .store
                        .tools()
                        .subagents()
                        .subagent_worktree_diff_id()
                        .set(String::new());
                    session
                        .store
                        .tools()
                        .subagents()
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
                        store
                            .tools()
                            .subagents()
                            .subagent_worktree_ids()
                            .update(|ids| {
                                ids.retain(|id| id != &subagent_id);
                            });
                        if store
                            .tools()
                            .subagents()
                            .subagent_worktree_diff_id()
                            .get_untracked()
                            == subagent_id
                            || (store
                                .tools()
                                .subagents()
                                .subagent_worktree_diff_open()
                                .get_untracked()
                                && store
                                    .tools()
                                    .subagents()
                                    .subagent_worktree_diff_title()
                                    .get_untracked()
                                    .contains(&subagent_id))
                        {
                            store
                                .tools()
                                .subagents()
                                .subagent_worktree_diff_open()
                                .set(false);
                            store
                                .tools()
                                .subagents()
                                .subagent_worktree_diff_id()
                                .set(String::new());
                            store
                                .tools()
                                .subagents()
                                .subagent_worktree_diff_files()
                                .set(Vec::new());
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
                        .files()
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
                    .files()
                    .open_files()
                    .get_untracked()
                    .iter()
                    .any(|t| t.dirty);
                if has_dirty {
                    store
                        .tools()
                        .files()
                        .pending_close_panel_confirm()
                        .set(true);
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
                        .files()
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
                        .files()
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
                    .files()
                    .workspace_search_case_sensitive()
                    .get_untracked();
                store
                    .tools()
                    .files()
                    .workspace_search_case_sensitive()
                    .set(next);
                let query = store
                    .tools()
                    .files()
                    .workspace_search_query()
                    .get_untracked();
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
                let next = !store
                    .tools()
                    .files()
                    .workspace_search_use_regex()
                    .get_untracked();
                store.tools().files().workspace_search_use_regex().set(next);
                let query = store
                    .tools()
                    .files()
                    .workspace_search_query()
                    .get_untracked();
                cx.flush_reactive()?;
                if !query.trim().is_empty() {
                    self.search_workspace_content_with_ctx(window_id, cx, context, query, 0)?;
                }
                Ok(())
            }
            CodingMsg::SetWorkspaceSearchFileGlob(glob) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .files()
                        .workspace_search_file_glob()
                        .set(glob);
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
                    if active_workspace_id(store) == project_id
                        && store.tools().files().selected_file_path().get_untracked() == path
                    {
                        store.tools().files().lsp_completions_path().set(path);
                        store.tools().files().lsp_completions().set(items);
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
                        .files()
                        .lsp_diagnostics()
                        .get_untracked()
                        .into_iter()
                        .filter(|row| row.path.trim().replace('\\', "/") != norm_target)
                        .collect();
                    merged.extend(diagnostics);
                    merged.truncate(200);
                    if store.tools().files().lsp_diagnostics().get_untracked() != merged {
                        store.tools().files().lsp_diagnostics().set(merged);
                        cx.flush_reactive()?;
                    }
                }
                Ok(())
            }
            CodingMsg::WorkspaceFilesWatchTriggered => {
                self.workspace_tree.schedule_watch_flush();
                Ok(())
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
                    if active_workspace_id(store) == project_id {
                        store.tools().git().diff_files().set(files);
                        store.tools().git().git_diff_truncated().set(truncated);
                        store.tools().git().staged_diff_files().set(staged_files);
                        store
                            .tools()
                            .git()
                            .staged_diff_truncated()
                            .set(staged_truncated);
                        store.tools().git().diff_full_expanded().set(true);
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
                    if active_workspace_id(store) == project_id {
                        if let Some(err) = error {
                            self.show_toast(store, "warning", format!("读取提交详情失败：{err}"));
                        } else {
                            store.tools().git().git_commit_preview_hash().set(hash);
                            store.tools().git().git_commit_preview_text().set(content);
                            store
                                .tools()
                                .git()
                                .git_commit_preview_truncated()
                                .set(truncated);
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
                    store
                        .tools()
                        .git()
                        .git_commit_preview_hash()
                        .set(String::new());
                    store
                        .tools()
                        .git()
                        .git_commit_preview_text()
                        .set(String::new());
                    store
                        .tools()
                        .git()
                        .git_commit_preview_truncated()
                        .set(false);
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
                        .files()
                        .lsp_hover_location()
                        .set(String::new());
                    session
                        .store
                        .tools()
                        .files()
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
                        .files()
                        .lsp_references_query()
                        .set(String::new());
                    session
                        .store
                        .tools()
                        .files()
                        .lsp_references()
                        .set(Vec::new());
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
                    if active_workspace_id(store) == project_id {
                        store.tools().files().lsp_status_label().set(status_label);
                        if let Some(rows) = diagnostics
                            && store.tools().files().lsp_diagnostics().get_untracked() != rows
                        {
                            store.tools().files().lsp_diagnostics().set(rows);
                        }
                        cx.flush_reactive()?;
                    }
                }
                Ok(())
            }
            CodingMsg::ToggleGitCommitAmend => {
                if let Some(session) = self.windows.get(&window_id) {
                    let next = !session
                        .store
                        .tools()
                        .git()
                        .git_commit_amend()
                        .get_untracked();
                    session.store.tools().git().git_commit_amend().set(next);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::ToggleDiffCommitExpanded => {
                if let Some(session) = self.windows.get(&window_id) {
                    let next = !session
                        .store
                        .tools()
                        .git()
                        .diff_commit_expanded()
                        .get_untracked();
                    session.store.tools().git().diff_commit_expanded().set(next);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::SetFilesTreeFilter(filter) => {
                self.set_workspace_tree_filter(window_id, cx, context, filter)
            }
            CodingMsg::ToggleFilesExpandedDir(dir) => {
                self.toggle_workspace_tree_dir(window_id, cx, context, dir)
            }
            CodingMsg::SetFilesShowAllDiagnostics(show) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .files()
                        .files_show_all_diagnostics()
                        .set(show);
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
                store.tools().git().git_commit_generating().set(false);
                if active_workspace_id(store) == project_id {
                    match result {
                        Ok(msg) => {
                            store.tools().git().draft_commit_message().set(msg);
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
                if active_workspace_id(store) == project_id {
                    if let Some(err) = error {
                        self.show_toast(store, "error", err);
                        self.sync_window_toast(window_id, cx)?;
                    } else {
                        store.tools().git().git_stash_preview_ref().set(stash_ref);
                        store.tools().git().git_stash_preview_files().set(files);
                        store
                            .tools()
                            .git()
                            .git_stash_preview_truncated()
                            .set(truncated);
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
                if active_workspace_id(store) == project_id {
                    match git {
                        Ok(payload) => Self::apply_git_payload(store, *payload),
                        Err(err) => Self::clear_git_state(store, err),
                    }
                    if let Ok(rows) = stashes {
                        store.tools().git().git_stashes().set(rows);
                    }
                    store
                        .tools()
                        .git()
                        .git_stash_preview_ref()
                        .set(String::new());
                    store
                        .tools()
                        .git()
                        .git_stash_preview_files()
                        .set(Vec::new());
                    store.tools().git().git_stash_preview_truncated().set(false);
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
                if active_workspace_id(store) == project_id {
                    match git {
                        Ok(payload) => Self::apply_git_payload(store, *payload),
                        Err(err) => Self::clear_git_state(store, err),
                    }
                    if let Ok(rows) = worktrees {
                        store.tools().git().git_worktrees().set(rows);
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
                        .git()
                        .git_worktree_force_remove()
                        .get_untracked();
                    session
                        .store
                        .tools()
                        .git()
                        .git_worktree_force_remove()
                        .set(next);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            CodingMsg::RequestGitInlineConfirm { kind, target } => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .git()
                        .pending_git_confirm_commit()
                        .set(match target.parse() {
                            Ok(index) if kind == "drop_stash" => {
                                git::shown_stash_commit(session.store, index).unwrap_or_default()
                            }
                            _ => String::new(),
                        });
                    session
                        .store
                        .tools()
                        .git()
                        .pending_git_confirm_kind()
                        .set(kind);
                    session
                        .store
                        .tools()
                        .git()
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
                        .git()
                        .pending_git_confirm_kind()
                        .set(String::new());
                    session
                        .store
                        .tools()
                        .git()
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
                let active_conversation = store.shell().active_conversation_id().get_untracked();
                self.sync_subagents_and_domain(store, &active_conversation)?;
                if !active_conversation.is_empty()
                    && let Ok(parsed_conversation) = ConversationId::new(&active_conversation)
                    && let Ok(view) = self
                        .harness_read()
                        .conversation_trajectory(&parsed_conversation)
                {
                    store
                        .tools()
                        .subagents()
                        .trajectory()
                        .set(trajectory_rows_from_view(&view));
                }
                cx.flush_reactive()?;
                Ok(())
            }
        }
    }

    /// The directory the window shows: the worktree of the active conversation, or the project's.
    pub(in crate::app) fn active_workspace_root(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<Option<PathBuf>, DesktopError> {
        workspace_root(&self.harness_read(), &active_workspace_id(store))
    }

    /// The directory of the active project, which its settings and MCP servers belong to.
    pub(in crate::app) fn active_project_root(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<Option<PathBuf>, DesktopError> {
        let project = store.shell().active_project_id().get_untracked();
        workspace_root(&self.harness_read(), &project)
    }

    pub(in crate::app) fn sync_subagents_live_state_from_store(
        &self,
        store: Store<WorkbenchStore>,
    ) {
        let rows = store.tools().subagents().subagents().get_untracked();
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

    pub(in crate::app) fn sync_subagents_live_state(
        &self,
        store: Store<WorkbenchStore>,
        subagents: &[SubagentNode],
    ) {
        let mut roles = store.tools().subagents().subagent_roles().get_untracked();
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
            store.tools().subagents().subagent_roles().set(roles);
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
        if store
            .tools()
            .subagents()
            .subagent_worktree_ids()
            .get_untracked()
            != worktree_ids
        {
            store
                .tools()
                .subagents()
                .subagent_worktree_ids()
                .set(worktree_ids);
        }

        let expanded = store
            .tools()
            .subagents()
            .expanded_subagent_id()
            .get_untracked();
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
            if store
                .tools()
                .subagents()
                .active_subagent_transcript()
                .get_untracked()
                != rows
            {
                store
                    .tools()
                    .subagents()
                    .active_subagent_transcript()
                    .set(rows);
            }
        }
    }

    pub(super) fn inspect_subagent_worktree_diff_with_ctx(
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

    pub(super) fn merge_subagent_worktree_with_ctx(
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

    pub(super) fn cleanup_subagent_worktree_with_ctx(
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
}

/// `None` when nothing is shown or the project is not bound to a directory. A missing worktree is
/// still named, so that nothing falls back to the project directory.
pub(in crate::app) fn workspace_root(
    harness: &LiliaHarnessRuntime,
    workspace_id: &str,
) -> Result<Option<PathBuf>, DesktopError> {
    if workspace_id.is_empty() {
        return Ok(None);
    }
    Ok(match WorkspaceRef::parse(workspace_id)? {
        WorkspaceRef::Conversation(conversation) => {
            match harness.conversation_workspace(&conversation)? {
                ConversationWorkspace::Worktree(worktree) => Some(worktree.directory.into()),
                _ => None,
            }
        }
        WorkspaceRef::Project(id) => harness
            .list_projects()?
            .iter()
            .find(|project| project.id == id)
            .and_then(project_workspace_root),
    })
}
