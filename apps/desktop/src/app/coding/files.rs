use super::*;
use crate::messages::WorktreeEnd;
use crate::store::WorkspaceTreeSnapshot;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use lilia_harness::WorkspaceCheckpointStore;

/// Names the worktree of a conversation as [`lilia_harness::WorkspaceRef::key`] does.
pub(in crate::app) fn worktree_key(conversation_id: &str) -> String {
    ConversationId::new(conversation_id)
        .map(|conversation| WorkspaceRef::Conversation(conversation).key())
        .unwrap_or_default()
}

/// Commands that run at the same time do not take it for their own change.
fn write_for_user(
    checkpoints: &WorkspaceCheckpointStore,
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
    content: &[u8],
) -> Result<(), String> {
    let written = checkpoints.watch_user(sandbox, &[rel_path], || {
        sandbox.write_atomic(rel_path, content)
    });
    written.map(|_| ()).map_err(|err| err.to_string())
}

/// See [`write_for_user`].
fn delete_for_user(
    checkpoints: &WorkspaceCheckpointStore,
    root: &Path,
    rel_path: &str,
) -> Result<(), String> {
    let outside = || format!("不允许删除工作区外路径: {rel_path}");
    let sandbox = WorkspaceSandbox::new(root).map_err(|_| outside())?;
    let target = sandbox.resolve_existing(rel_path).map_err(|_| outside())?;
    if target.is_dir() {
        return Err(String::from("暂仅支持删除单个文件"));
    }
    checkpoints
        .watch_user(&sandbox, &[rel_path], || std::fs::remove_file(&target))
        .map_err(|err| format!("删除文件失败 {rel_path}: {err}"))
}

impl LiliaDesktopApp {
    pub fn refresh_workspace_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.refresh_workspace_files_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn refresh_workspace_files_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.sync_workspace_tree_for_project(window_id, context, false)?;
        self.invalidate_workspace_tree_dirs(window_id, cx, context, None, true)?;
        self.schedule_open_tabs_disk_check(window_id, cx, context);
        if self.dispatch_context_for(window_id, context).is_none() {
            cx.flush_reactive()?;
        }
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

    pub(in crate::app) fn select_workspace_file_force(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        self.select_workspace_file_impl(window_id, cx, None, rel_path, true)
    }

    pub(in crate::app) fn select_workspace_file_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        self.select_workspace_file_impl(window_id, cx, context, rel_path, false)
    }

    pub(super) fn select_workspace_file_impl(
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
        let active_project = active_workspace_id(store);
        let trimmed = rel_path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            Self::clear_selected_file_fields(store);
            cx.flush_reactive()?;
            return Ok(());
        }
        Self::sync_active_tab_into_open_files(store);
        if !store
            .tools()
            .files()
            .selected_dir_path()
            .get_untracked()
            .is_empty()
        {
            store.tools().files().selected_dir_path().set(String::new());
        }
        if store
            .tools()
            .files()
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
                                    private: is_private_file(&root, &trimmed),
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
                                private: is_private_file(&root, &trimmed),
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
                private: is_private_file(&root, &trimmed),
                image_slot: slot.clone(),
                image_size: Some([width, height]),
                disk_mtime_nanos: mtime_nanos,
                disk_hash: content_hash,
                conflict_detected: false,
                conflict_disk_content: String::new(),
                conflict_disk_mtime_nanos: 0,
                conflict_disk_hash: 0,
            };
            let mut tabs = store.tools().files().open_files().get_untracked();
            tabs.push(tab.clone());
            store.tools().files().open_files().set(tabs);
            store
                .tools()
                .files()
                .open_files_project_id()
                .set(active_project);
            Self::load_tab_into_selected_fields(store, &tab);
            store
                .tools()
                .files()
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
            private: is_private_file(&root, &trimmed),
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
        let mut tabs = store.tools().files().open_files().get_untracked();
        tabs.push(tab.clone());
        store.tools().files().open_files().set(tabs);
        store
            .tools()
            .files()
            .open_files_project_id()
            .set(active_project);
        Self::load_tab_into_selected_fields(store, &tab);
        if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
            let lsp_manager = self.harness_read().lsp_manager();
            let status = describe_lsp_status(&lsp_manager, &sandbox, &tab.path);
            store.tools().files().lsp_status_label().set(status);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn refresh_workspace_files_in_store(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let workspace_id = active_workspace_id(store);
        let root = self.active_workspace_root(store)?;
        self.sync_workspace_files(store, &workspace_id, root);
        Ok(())
    }

    pub(in crate::app) fn sync_open_files_project_tabs(
        store: Store<WorkbenchStore>,
        active_project_id: &str,
    ) {
        let prev_project = store
            .tools()
            .files()
            .open_files_project_id()
            .get_untracked();
        if prev_project != active_project_id {
            if !prev_project.is_empty() {
                let current_tabs = store.tools().files().open_files().get_untracked();
                let current_active = store.tools().files().selected_file_path().get_untracked();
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
                let mut stashed = store.tools().files().stashed_open_files().get_untracked();
                stashed.retain(|entry| entry.project_id != prev_project);
                if !current_tabs.is_empty() {
                    stashed.push(StashedProjectTabs {
                        project_id: prev_project,
                        active_path: fallback_active,
                        tabs: current_tabs,
                    });
                }
                store.tools().files().stashed_open_files().set(stashed);
            }
            let mut stashed = store.tools().files().stashed_open_files().get_untracked();
            if let Some(pos) = stashed
                .iter()
                .position(|entry| entry.project_id == active_project_id)
            {
                let restored = stashed.remove(pos);
                store.tools().files().stashed_open_files().set(stashed);
                store
                    .tools()
                    .files()
                    .open_files()
                    .set(restored.tabs.clone());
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
                store.tools().files().open_files().set(Vec::new());
                Self::clear_selected_file_fields(store);
            }
            store
                .tools()
                .files()
                .open_files_project_id()
                .set(active_project_id.to_owned());
            store
                .tools()
                .files()
                .pending_close_dirty_tab()
                .set(String::new());
            store
                .tools()
                .files()
                .pending_close_panel_confirm()
                .set(false);
        }
    }

    fn sync_workspace_files(
        &self,
        store: Store<WorkbenchStore>,
        active_project_id: &str,
        root: Option<PathBuf>,
    ) {
        Self::sync_open_files_project_tabs(store, active_project_id);

        let needs_root_sync = store.tools().files().workspace_tree().with(|snap| {
            snap.project_id != active_project_id || !snap.dir_children.contains_key("")
        });
        if needs_root_sync {
            let next_tree = match root.as_deref() {
                Some(dir) if dir.is_dir() => build_root_tree_snapshot_sync(active_project_id, dir),
                _ => WorkspaceTreeSnapshot {
                    project_id: active_project_id.to_owned(),
                    ..Default::default()
                },
            };
            store
                .tools()
                .files()
                .workspace_tree()
                .set(Arc::new(next_tree));
        }
        let (entries, truncated) = match root {
            Some(dir) if dir.is_dir() => collect_workspace_files_with_truncated(&dir),
            _ => (Vec::new(), false),
        };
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
            .with(|cur| *cur != entries);
        if changed {
            store.tools().files().workspace_files().set(entries);
        }
    }

    pub fn mark_workspace_file_dirty(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let path = store.tools().files().selected_file_path().get_untracked();
        if !path.is_empty()
            && !store
                .tools()
                .files()
                .selected_file_readonly()
                .get_untracked()
        {
            if !store.tools().files().selected_file_dirty().get_untracked() {
                store.tools().files().selected_file_dirty().set(true);
            }
            let content = store
                .tools()
                .files()
                .selected_file_content()
                .get_untracked();
            let outline = compute_file_outline_rows(&path, &content);
            store.tools().files().selected_file_outline().set(outline);
            if !store
                .tools()
                .files()
                .lsp_completions()
                .get_untracked()
                .is_empty()
            {
                store.tools().files().lsp_completions().set(Vec::new());
            }
            Self::sync_active_tab_into_open_files(store);
            self.schedule_lsp_sync(window_id);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    /// `content` of `rel_path` is on disk now. What was typed while it was being saved stays unsaved.
    pub(super) fn mark_file_saved(
        &mut self,
        window_id: WindowId,
        workspace_id: &str,
        rel_path: &str,
        content: &str,
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let files = session.store.tools().files();
        Self::sync_active_tab_into_open_files(session.store);
        let mark = |tabs: &mut [OpenFileTab]| {
            let tab = tabs.iter_mut().find(|tab| tab.path == rel_path)?;
            tab.dirty = tab.content != content;
            tab.conflict_detected = false;
            tab.conflict_disk_content.clear();
            tab.disk_hash = content_hash(content.as_bytes());
            Some(tab.dirty)
        };
        if files.open_files_project_id().get_untracked() != workspace_id {
            let mut stashed = files.stashed_open_files().get_untracked();
            if let Some(stash) = stashed
                .iter_mut()
                .find(|stash| stash.project_id == workspace_id)
            {
                mark(&mut stash.tabs);
                files.stashed_open_files().set(stashed);
            }
            return;
        }
        let mut tabs = files.open_files().get_untracked();
        let Some(dirty) = mark(&mut tabs) else {
            return;
        };
        files.open_files().set(tabs);
        if files.selected_file_path().get_untracked() == rel_path {
            files.selected_file_dirty().set(dirty);
            files.selected_file_disk_conflict().set(false);
            if dirty {
                self.schedule_lsp_sync(window_id);
            }
        }
    }

    fn schedule_lsp_sync(&mut self, window_id: WindowId) {
        self.timers.lsp_sync_at = Some((
            window_id,
            std::time::Instant::now() + std::time::Duration::from_millis(350),
        ));
    }

    pub fn save_workspace_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        self.save_workspace_file_impl(window_id, cx, context, false)
    }

    pub(super) fn save_workspace_file_impl(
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
        let rel_path = store.tools().files().selected_file_path().get_untracked();
        if rel_path.trim().is_empty()
            || store
                .tools()
                .files()
                .selected_file_readonly()
                .get_untracked()
        {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "未绑定项目工作区，无法保存文件",
            ))));
        };
        let content = store
            .tools()
            .files()
            .selected_file_content()
            .get_untracked();
        let active_project = active_workspace_id(store);
        let expected_hash = store
            .tools()
            .files()
            .open_files()
            .get_untracked()
            .iter()
            .find(|t| t.path == rel_path)
            .map(|t| t.disk_hash)
            .unwrap_or(0);
        let lsp_manager = self.harness_read().lsp_manager();
        let checkpoints = self.harness_read().engine().checkpoint_store();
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
                let sandbox = WorkspaceSandbox::new(&root);
                let result = match &sandbox {
                    Ok(sandbox) => {
                        write_for_user(&checkpoints, sandbox, &rel_path, content.as_bytes())
                            .map_err(|err| format!("保存文件失败 {rel_path}: {err}"))
                    }
                    Err(err) => Err(err.to_string()),
                };
                let saved = result.is_ok();
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFileSaved {
                        project_id: active_project.clone(),
                        rel_path: rel_path.clone(),
                        result: result.map(|_| content),
                    }
                    .into(),
                );
                if let Ok(sandbox) = sandbox
                    && saved
                {
                    let diagnostics =
                        collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &rel_path, true);
                    dispatch_ctx.dispatch(
                        CodingMsg::LspStatusUpdated {
                            project_id: active_project,
                            status_label: describe_lsp_status(&lsp_manager, &sandbox, &rel_path),
                            rel_path,
                            diagnostics,
                        }
                        .into(),
                    );
                }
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
        write_for_user(&checkpoints, &sandbox, &rel_path, content.as_bytes()).map_err(|err| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "保存文件失败 {rel_path}: {err}"
            )))
        })?;
        self.mark_file_saved(window_id, &active_project, &rel_path, &content);
        if let Ok(project_id) = WorkspaceRef::parse(&active_project) {
            let _ = self
                .harness_read()
                .notify_project_file_saved(&project_id, &rel_path);
        }
        let _ = self.sync_git_passive(store);
        let msg = format!("已保存文件：{rel_path}");
        self.show_toast(store, "success", msg);
        cx.flush_reactive()?;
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
        let next = !store.tools().files().new_file_form_open().get_untracked();
        store.tools().files().new_file_form_open().set(next);
        if next {
            store.tools().files().new_dir_form_open().set(false);
            store
                .tools()
                .files()
                .draft_new_dir_path()
                .set(String::new());
            store
                .tools()
                .files()
                .rename_path_target()
                .set(String::new());
            store.tools().files().draft_rename_path().set(String::new());
        } else {
            store
                .tools()
                .files()
                .draft_new_file_path()
                .set(String::new());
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
        let next = !store.tools().files().new_dir_form_open().get_untracked();
        store.tools().files().new_dir_form_open().set(next);
        if next {
            store.tools().files().new_file_form_open().set(false);
            store
                .tools()
                .files()
                .draft_new_file_path()
                .set(String::new());
            store
                .tools()
                .files()
                .rename_path_target()
                .set(String::new());
            store.tools().files().draft_rename_path().set(String::new());
        } else {
            store
                .tools()
                .files()
                .draft_new_dir_path()
                .set(String::new());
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
        store.tools().files().new_file_form_open().set(false);
        store
            .tools()
            .files()
            .draft_new_file_path()
            .set(String::new());
        store.tools().files().new_dir_form_open().set(false);
        store
            .tools()
            .files()
            .draft_new_dir_path()
            .set(String::new());
        store
            .tools()
            .files()
            .rename_path_target()
            .set(trimmed.clone());
        store.tools().files().draft_rename_path().set(trimmed);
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
        store
            .tools()
            .files()
            .rename_path_target()
            .set(String::new());
        store.tools().files().draft_rename_path().set(String::new());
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

    pub(in crate::app) fn create_workspace_dir_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let raw = store.tools().files().draft_new_dir_path().get_untracked();
        let rel_path = raw.trim().replace('\\', "/");
        if rel_path.is_empty() || rel_path.starts_with('/') {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入合法的工作区相对目录路径",
            ))));
        }
        let project_id = self.active_workspace_ref(store)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = match guard.workspace_create_dir(&project_id, &rel_path) {
                    Ok(_) => Ok(()),
                    Err(err) => Err(format!("创建文件夹失败: {err}")),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceDirCreated {
                        project_id: project_id.key(),
                        rel_path,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        self.harness_read()
            .workspace_create_dir(&project_id, &rel_path)?;
        store
            .tools()
            .files()
            .draft_new_dir_path()
            .set(String::new());
        store.tools().files().new_dir_form_open().set(false);
        store
            .tools()
            .files()
            .selected_dir_path()
            .set(rel_path.clone());
        let changed = affected_dirs_for_paths(&[rel_path.as_str()]);
        self.invalidate_workspace_tree_dirs(window_id, cx, None, Some(changed), true)?;
        let _ = self.sync_git_passive(store);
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

    pub(in crate::app) fn rename_workspace_path_with_ctx(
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
            .files()
            .rename_path_target()
            .get_untracked()
            .trim()
            .replace('\\', "/");
        let to_rel = store
            .tools()
            .files()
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
            .files()
            .workspace_tree()
            .with(|snap| {
                snap.dir_children
                    .values()
                    .flat_map(|rows| rows.iter())
                    .find(|e| e.path == from_rel)
                    .map(|e| e.is_dir)
            })
            .unwrap_or_else(|| {
                store.tools().files().workspace_files().with(|files| {
                    files
                        .iter()
                        .find(|e| e.path == from_rel)
                        .is_some_and(|e| e.is_dir)
                })
            });
        let project_id = self.active_workspace_ref(store)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = match guard.workspace_rename_path(&project_id, &from_rel, &to_rel) {
                    Ok(_) => Ok(()),
                    Err(err) => Err(format!("重命名失败: {err}")),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspacePathRenamed {
                        project_id: project_id.key(),
                        from_rel,
                        to_rel,
                        is_dir,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        self.harness_read()
            .workspace_rename_path(&project_id, &from_rel, &to_rel)?;
        store
            .tools()
            .files()
            .rename_path_target()
            .set(String::new());
        store.tools().files().draft_rename_path().set(String::new());
        Self::update_paths_after_rename(store, &from_rel, &to_rel, is_dir);
        if is_dir {
            self.prune_workspace_tree_prefix(window_id, &from_rel);
        }
        let changed = affected_dirs_for_paths(&[from_rel.as_str(), to_rel.as_str()]);
        self.invalidate_workspace_tree_dirs(window_id, cx, None, Some(changed), true)?;
        let _ = self.sync_git_passive(store);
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
        let project_id = self.active_workspace_ref(store)?;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().expect("harness lock poisoned");
                let result = match guard.workspace_delete_dir(&project_id, &trimmed, true) {
                    Ok(()) => Ok(()),
                    Err(err) => Err(format!("删除文件夹失败 {trimmed}: {err}")),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceDirDeleted {
                        project_id: project_id.key(),
                        rel_path: trimmed,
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
        self.prune_workspace_tree_prefix(window_id, &trimmed);
        let changed = affected_dirs_for_paths(&[trimmed.as_str()]);
        self.invalidate_workspace_tree_dirs(window_id, cx, None, Some(changed), true)?;
        let _ = self.sync_git_passive(store);
        self.show_toast(store, "info", format!("已删除文件夹：{trimmed}"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn update_paths_after_rename(
        store: Store<WorkbenchStore>,
        from_rel: &str,
        to_rel: &str,
        is_dir: bool,
    ) {
        let mut tabs = store.tools().files().open_files().get_untracked();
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
            store.tools().files().open_files().set(tabs);
        }

        let selected_file = store.tools().files().selected_file_path().get_untracked();
        if selected_file == from_rel {
            store
                .tools()
                .files()
                .selected_file_path()
                .set(to_rel.to_owned());
            let lang = crate::panels::files_view::language_for_path(to_rel)
                .unwrap_or("")
                .to_owned();
            store.tools().files().selected_file_language().set(lang);
        } else if is_dir && let Some(suffix) = selected_file.strip_prefix(&dir_prefix) {
            let next_path = format!("{to_rel}/{suffix}");
            store.tools().files().selected_file_path().set(next_path);
        }

        let selected_dir = store.tools().files().selected_dir_path().get_untracked();
        if selected_dir == from_rel {
            store
                .tools()
                .files()
                .selected_dir_path()
                .set(to_rel.to_owned());
        } else if is_dir && let Some(suffix) = selected_dir.strip_prefix(&dir_prefix) {
            store
                .tools()
                .files()
                .selected_dir_path()
                .set(format!("{to_rel}/{suffix}"));
        }
    }

    pub(super) fn clear_paths_under_deleted_dir(store: Store<WorkbenchStore>, rel_dir: &str) {
        let prefix = format!("{rel_dir}/");
        let mut tabs = store.tools().files().open_files().get_untracked();
        let before = tabs.len();
        tabs.retain(|tab| tab.path != rel_dir && !tab.path.starts_with(&prefix));
        if tabs.len() != before {
            store.tools().files().open_files().set(tabs);
        }
        let selected_dir = store.tools().files().selected_dir_path().get_untracked();
        if selected_dir == rel_dir || selected_dir.starts_with(&prefix) {
            store.tools().files().selected_dir_path().set(String::new());
        }
        let rename_target = store.tools().files().rename_path_target().get_untracked();
        if rename_target == rel_dir || rename_target.starts_with(&prefix) {
            store
                .tools()
                .files()
                .rename_path_target()
                .set(String::new());
            store.tools().files().draft_rename_path().set(String::new());
        }
        let selected_file = store.tools().files().selected_file_path().get_untracked();
        if selected_file == rel_dir || selected_file.starts_with(&prefix) {
            if let Some(first_tab) = store
                .tools()
                .files()
                .open_files()
                .get_untracked()
                .first()
                .cloned()
            {
                Self::load_tab_into_selected_fields(store, &first_tab);
            } else {
                Self::clear_selected_file_fields(store);
            }
        }
    }

    pub fn create_workspace_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.create_workspace_file_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn create_workspace_file_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let raw = store.tools().files().draft_new_file_path().get_untracked();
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
        let active_project = active_workspace_id(store);
        let checkpoints = self.harness_read().engine().checkpoint_store();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let result = match WorkspaceSandbox::new(&root) {
                    Ok(sandbox) => {
                        if sandbox.resolve_existing(&rel_path).is_ok() {
                            Err(format!("文件已存在：{rel_path}"))
                        } else if sandbox.resolve_for_write(&rel_path).is_err() {
                            Err(String::from("请输入合法的工作区相对文件路径"))
                        } else {
                            match write_for_user(&checkpoints, &sandbox, &rel_path, b"") {
                                Ok(_) => Ok(()),
                                Err(err) => Err(format!("创建文件失败: {err}")),
                            }
                        }
                    }
                    Err(err) => Err(err.to_string()),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFileCreated {
                        project_id: active_project,
                        rel_path,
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
        write_for_user(&checkpoints, &sandbox, &rel_path, b"").map_err(|err| {
            DesktopError::Harness(HarnessError::Agent(format!("创建文件失败: {err}")))
        })?;
        store
            .tools()
            .files()
            .draft_new_file_path()
            .set(String::new());
        store.tools().files().new_file_form_open().set(false);
        let changed = affected_dirs_for_paths(&[rel_path.as_str()]);
        self.invalidate_workspace_tree_dirs(window_id, cx, None, Some(changed), true)?;
        let _ = self.sync_git_passive(store);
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
        let active_project = active_workspace_id(store);
        let checkpoints = self.harness_read().engine().checkpoint_store();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            std::thread::spawn(move || {
                let result = delete_for_user(&checkpoints, &root, &trimmed);
                dispatch_ctx.dispatch(
                    CodingMsg::WorkspaceFileDeleted {
                        project_id: active_project,
                        rel_path: trimmed,
                        result,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        delete_for_user(&checkpoints, &root, &trimmed)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err)))?;
        Self::remove_tab_from_open_files(store, &trimmed);
        let changed = affected_dirs_for_paths(&[trimmed.as_str()]);
        self.invalidate_workspace_tree_dirs(window_id, cx, None, Some(changed), true)?;
        let _ = self.sync_git_passive(store);
        let msg = format!("已删除文件：{trimmed}");
        self.show_toast(store, "info", msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn search_workspace_content_with_ctx(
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
        store
            .tools()
            .files()
            .workspace_search_query()
            .set(trimmed.clone());
        if trimmed.is_empty() {
            store.tools().files().workspace_search_loading().set(false);
            store.tools().files().workspace_search_offset().set(0);
            store
                .tools()
                .files()
                .workspace_search_hits()
                .set(Vec::new());
            store.tools().files().workspace_search_has_more().set(false);
            store
                .tools()
                .files()
                .workspace_search_skipped_files()
                .set(0);
            store
                .tools()
                .files()
                .workspace_search_error()
                .set(String::new());
            cx.flush_reactive()?;
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            store.tools().files().workspace_search_loading().set(false);
            store
                .tools()
                .files()
                .workspace_search_error()
                .set(String::from("请先打开绑定工作区的项目"));
            cx.flush_reactive()?;
            return Ok(());
        };
        let case_sensitive = store
            .tools()
            .files()
            .workspace_search_case_sensitive()
            .get_untracked();
        let use_regex = store
            .tools()
            .files()
            .workspace_search_use_regex()
            .get_untracked();
        let file_glob = store
            .tools()
            .files()
            .workspace_search_file_glob()
            .get_untracked();

        store.tools().files().workspace_search_loading().set(true);
        store
            .tools()
            .files()
            .workspace_search_error()
            .set(String::new());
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
        store.tools().files().workspace_search_loading().set(false);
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
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn open_workspace_search_hit_with_ctx(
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
                .files()
                .pending_editor_jump()
                .get_untracked()
                .map(|(_, _, _, seq)| seq.wrapping_add(1))
                .unwrap_or(1)
                .max(1);
            store.tools().files().pending_editor_jump().set(Some((
                normalized.clone(),
                line.max(1),
                1,
                next_seq,
            )));
            if store.tools().files().selected_file_path().get_untracked() == normalized {
                cx.flush_reactive()?;
                return Ok(());
            }
        }
        self.select_workspace_file_with_ctx(window_id, cx, context, &normalized)
    }

    /// The unsaved files of `workspace` in all windows.
    pub(in crate::app) fn unsaved_files_in(&self, workspace: &str) -> BTreeSet<String> {
        self.windows
            .values()
            .flat_map(|session| crate::store::unsaved_files(session.store))
            .filter_map(|(owner, path)| (owner == workspace).then_some(path))
            .collect()
    }

    pub(in crate::app) fn unsaved_files_lost_by(
        &self,
        action: &PendingConfirmAction,
    ) -> BTreeSet<String> {
        match action {
            PendingConfirmAction::DeleteProject(project) => self.unsaved_files_in(project),
            PendingConfirmAction::EndWorktree {
                conversation_id,
                end: WorktreeEnd::Delete | WorktreeEnd::Remove,
                ..
            } => self.unsaved_files_beside(conversation_id),
            _ => BTreeSet::new(),
        }
    }

    /// The other conversations that have the worktree of `conversation_id` as their own, by title.
    /// It then stays when this conversation gives it up.
    pub(in crate::app) fn sharing_worktree(&self, conversation_id: &str) -> Vec<String> {
        ConversationId::new(conversation_id)
            .ok()
            .and_then(|conversation| {
                let workspaces = self.harness_read().workspaces();
                workspaces.sharing_worktree(&conversation).ok()
            })
            .unwrap_or_default()
    }

    /// Every workspace that goes with the worktree of `conversation_id`, by key.
    pub(in crate::app) fn workspaces_beside(&self, conversation_id: &str) -> Vec<String> {
        if !self.sharing_worktree(conversation_id).is_empty() {
            return vec![worktree_key(conversation_id)];
        }
        self.worktree_path(conversation_id)
            .and_then(|path| self.workspaces_under(&path).ok())
            .unwrap_or_else(|| vec![worktree_key(conversation_id)])
    }

    pub(in crate::app) fn unsaved_files_beside(&self, conversation_id: &str) -> BTreeSet<String> {
        self.workspaces_beside(conversation_id)
            .iter()
            .flat_map(|workspace| self.unsaved_files_in(workspace))
            .collect()
    }

    pub(in crate::app) fn worktree_path(&self, conversation_id: &str) -> Option<String> {
        let conversation = ConversationId::new(conversation_id).ok()?;
        let workspace = self.harness_read().conversation_workspace(&conversation);
        match workspace.ok()? {
            ConversationWorkspace::Worktree(worktree) => Some(worktree.path),
            _ => None,
        }
    }

    /// Whether any conversation is at work in `path`, its own worktree or that of a project.
    pub(in crate::app) fn directory_in_use(
        &self,
        store: Store<WorkbenchStore>,
        path: &str,
    ) -> Result<bool, DesktopError> {
        let workspaces = self.workspaces_under(path)?;
        let conversations = self.harness_read().list_conversations()?;
        Ok(conversations.iter().any(|conversation| {
            let id = conversation.id.as_str();
            let key = match conversation.workspace {
                ConversationWorkspace::Worktree(_) => worktree_key(id),
                _ => conversation.project_id.as_str().to_owned(),
            };
            workspaces.contains(&key)
                && (self.is_conversation_running(store, id)
                    || matches!(
                        self.harness_read().run_states().state(&conversation.id),
                        ConversationRunState::Running | ConversationRunState::WaitingUser
                    ))
        }))
    }

    /// The projects and conversations whose directory is `path` or inside it, by workspace key.
    pub(super) fn workspaces_under(&self, path: &str) -> Result<Vec<String>, DesktopError> {
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let removed = real(Path::new(path.trim()));
        let harness = self.harness_read();
        let projects = harness.list_projects()?.into_iter().filter_map(|project| {
            let root = project_workspace_root(&project)?;
            Some((project.id.as_str().to_owned(), root))
        });
        let worktrees = harness.conversation_worktrees()?;
        let worktrees = worktrees.into_iter().map(|(conversation, worktree)| {
            let key = WorkspaceRef::Conversation(conversation).key();
            (key, PathBuf::from(worktree.directory))
        });
        Ok(projects
            .chain(worktrees)
            .filter(|(_, root)| real(root).starts_with(&removed))
            .map(|(key, _)| key)
            .collect())
    }

    pub(super) fn unsaved_files_under(&self, path: &str) -> Result<BTreeSet<String>, DesktopError> {
        let workspaces = self.workspaces_under(path)?;
        Ok(workspaces
            .iter()
            .flat_map(|workspace| self.unsaved_files_in(workspace))
            .collect())
    }

    /// Forgets the open files of a workspace that is gone, in all windows.
    pub(in crate::app) fn drop_open_files_of(&mut self, workspace: &str) {
        let mut changed = None;
        for (&window_id, session) in &self.windows {
            let files = session.store.tools().files();
            files
                .stashed_open_files()
                .update(|stashed| stashed.retain(|stash| stash.project_id != workspace));
            if files.open_files_project_id().get_untracked() == workspace {
                files.open_files().set(Vec::new());
                files.pending_close_dirty_tab().set(String::new());
                files.pending_close_panel_confirm().set(false);
                Self::clear_selected_file_fields(session.store);
                changed = Some(window_id);
            }
        }
        if let Some(window_id) = changed {
            // It makes every window draw what changed.
            self.tasks.dispatch(window_id, ShellMsg::RunStatesChanged);
        }
        self.sync_unsaved_files();
    }

    /// Tells the agent which files have unsaved edits in any window, so that it does not write them.
    pub(in crate::app) fn sync_unsaved_files(&mut self) {
        let mut tabs = BTreeSet::new();
        for session in self.windows.values() {
            tabs.extend(crate::store::unsaved_files(session.store));
        }
        if tabs == self.unsaved_tabs {
            return;
        }
        let harness = self.harness_read();
        let mut sandboxes = BTreeMap::new();
        let files = tabs
            .iter()
            .filter_map(|(workspace, path)| {
                sandboxes
                    .entry(workspace)
                    .or_insert_with(|| {
                        let root = workspace_root(&harness, workspace).ok()??;
                        WorkspaceSandbox::new(&root).ok()
                    })
                    .as_ref()?
                    .resolve_for_write(path)
                    .ok()
            })
            .collect();
        harness.set_unsaved_files(files);
        drop(harness);
        self.unsaved_tabs = tabs;
    }

    pub(super) fn sync_active_tab_into_open_files(store: Store<WorkbenchStore>) {
        let active_path = store.tools().files().selected_file_path().get_untracked();
        if active_path.is_empty() {
            return;
        }
        let mut tabs = store.tools().files().open_files().get_untracked();
        if let Some(tab) = tabs.iter_mut().find(|t| t.path == active_path) {
            let content = store
                .tools()
                .files()
                .selected_file_content()
                .get_untracked();
            let dirty = store.tools().files().selected_file_dirty().get_untracked();
            let conflict = store
                .tools()
                .files()
                .selected_file_disk_conflict()
                .get_untracked();
            if tab.content != content || tab.dirty != dirty || tab.conflict_detected != conflict {
                tab.content = content;
                tab.dirty = dirty;
                tab.conflict_detected = conflict;
                store.tools().files().open_files().set(tabs);
            }
        }
    }

    pub(super) fn load_tab_into_selected_fields(store: Store<WorkbenchStore>, tab: &OpenFileTab) {
        store
            .tools()
            .files()
            .selected_file_path()
            .set(tab.path.clone());
        store
            .tools()
            .files()
            .selected_file_content()
            .set(tab.content.clone());
        store
            .tools()
            .files()
            .selected_file_language()
            .set(tab.language.clone());
        store
            .tools()
            .files()
            .selected_file_truncated()
            .set(tab.truncated);
        store
            .tools()
            .files()
            .selected_file_readonly()
            .set(tab.readonly);
        store.tools().files().selected_file_dirty().set(tab.dirty);
        store
            .tools()
            .files()
            .selected_file_is_image()
            .set(tab.is_image);
        store
            .tools()
            .files()
            .selected_file_image_slot()
            .set(tab.image_slot.clone());
        store
            .tools()
            .files()
            .selected_file_image_size()
            .set(tab.image_size);
        store
            .tools()
            .files()
            .selected_file_disk_conflict()
            .set(tab.conflict_detected);
        let outline = if tab.readonly || tab.is_image {
            Vec::new()
        } else {
            compute_file_outline_rows(&tab.path, &tab.content)
        };
        store.tools().files().selected_file_outline().set(outline);
        store
            .tools()
            .files()
            .lsp_completions_path()
            .set(String::new());
        store.tools().files().lsp_completions().set(Vec::new());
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
    }

    pub(super) fn clear_selected_file_fields(store: Store<WorkbenchStore>) {
        store
            .tools()
            .files()
            .selected_file_path()
            .set(String::new());
        store
            .tools()
            .files()
            .selected_file_content()
            .set(String::new());
        store
            .tools()
            .files()
            .selected_file_language()
            .set(String::new());
        store.tools().files().selected_file_truncated().set(false);
        store.tools().files().selected_file_readonly().set(false);
        store.tools().files().selected_file_dirty().set(false);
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
            .selected_file_outline()
            .set(Vec::new());
        store
            .tools()
            .files()
            .lsp_completions_path()
            .set(String::new());
        store.tools().files().lsp_completions().set(Vec::new());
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
    }

    pub(super) fn remove_tab_from_open_files(store: Store<WorkbenchStore>, rel_path: &str) {
        let mut tabs = store.tools().files().open_files().get_untracked();
        let Some(pos) = tabs.iter().position(|t| t.path == rel_path) else {
            if store.tools().files().selected_file_path().get_untracked() == rel_path {
                Self::clear_selected_file_fields(store);
            }
            return;
        };
        tabs.remove(pos);
        store.tools().files().open_files().set(tabs.clone());
        if store
            .tools()
            .files()
            .pending_close_dirty_tab()
            .get_untracked()
            == rel_path
        {
            store
                .tools()
                .files()
                .pending_close_dirty_tab()
                .set(String::new());
        }
        if store.tools().files().selected_file_path().get_untracked() == rel_path {
            if tabs.is_empty() {
                Self::clear_selected_file_fields(store);
            } else {
                let next_idx = pos.min(tabs.len() - 1);
                Self::load_tab_into_selected_fields(store, &tabs[next_idx]);
            }
        }
    }

    pub(super) fn read_workspace_file_mtime_and_hash(
        &self,
        store: Store<WorkbenchStore>,
        rel_path: &str,
    ) -> (u128, u64) {
        let Ok(Some(root)) = self.active_workspace_root(store) else {
            return (0, 0);
        };
        compute_workspace_file_mtime_and_hash(&root, rel_path).unwrap_or((0, 0))
    }

    pub(super) fn check_open_tabs_disk_conflicts_sync(
        &self,
        store: Store<WorkbenchStore>,
        root: &Path,
    ) {
        let active_path = store.tools().files().selected_file_path().get_untracked();
        let mut tabs = store.tools().files().open_files().get_untracked();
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
                    store
                        .tools()
                        .files()
                        .selected_file_disk_conflict()
                        .set(true);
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
                    store
                        .tools()
                        .files()
                        .selected_file_content()
                        .set(disk_content);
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
                }
                changed = true;
            }
        }
        if changed {
            store.tools().files().open_files().set(tabs);
        }
    }

    pub(super) fn activate_workspace_tab_with_ctx(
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
        let tabs = store.tools().files().open_files().get_untracked();
        let Some(tab) = tabs.iter().find(|t| t.path == rel_path).cloned() else {
            return self.select_workspace_file_with_ctx(window_id, cx, context, rel_path);
        };
        Self::load_tab_into_selected_fields(store, &tab);
        let active_project = active_workspace_id(store);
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
                store
                    .tools()
                    .files()
                    .lsp_status_label()
                    .set(describe_lsp_status(&lsp_manager, &sandbox, &tab.path));
            }
        } else if tab.is_image {
            store
                .tools()
                .files()
                .lsp_status_label()
                .set(String::from("语言服务：不适用"));
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn close_workspace_tab_with_ctx(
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
        let tabs = store.tools().files().open_files().get_untracked();
        if let Some(tab) = tabs.iter().find(|t| t.path == rel_path)
            && tab.dirty
            && !force
        {
            store
                .tools()
                .files()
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

    pub(super) fn confirm_close_dirty_tab_with_ctx(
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
        store
            .tools()
            .files()
            .pending_close_dirty_tab()
            .set(String::new());
        if save {
            let tabs = store.tools().files().open_files().get_untracked();
            if let Some(tab) = tabs.iter().find(|t| t.path == rel_path) {
                let Some(root) = self.active_workspace_root(store)? else {
                    return Ok(());
                };
                let sandbox = WorkspaceSandbox::new(&root)
                    .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
                let checkpoints = self.harness_read().engine().checkpoint_store();
                write_for_user(&checkpoints, &sandbox, rel_path, tab.content.as_bytes()).map_err(
                    |err| {
                        DesktopError::Harness(HarnessError::Agent(format!(
                            "保存文件失败 {rel_path}: {err}"
                        )))
                    },
                )?;
                if let Ok(project_id) = self.active_workspace_ref(store) {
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

    pub(super) fn save_all_dirty_workspace_files_with_ctx(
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
        store
            .tools()
            .files()
            .pending_close_panel_confirm()
            .set(false);
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let sandbox = WorkspaceSandbox::new(&root)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        let mut tabs = store.tools().files().open_files().get_untracked();
        let mut saved_count = 0usize;
        let active_path = store.tools().files().selected_file_path().get_untracked();
        let checkpoints = self.harness_read().engine().checkpoint_store();
        for tab in &mut tabs {
            if tab.dirty && !tab.readonly && !tab.is_image {
                write_for_user(&checkpoints, &sandbox, &tab.path, tab.content.as_bytes()).map_err(
                    |err| {
                        DesktopError::Harness(HarnessError::Agent(format!(
                            "保存文件失败 {}: {err}",
                            tab.path
                        )))
                    },
                )?;
                let (mtime_nanos, hash) =
                    compute_workspace_file_mtime_and_hash(&root, &tab.path).unwrap_or((0, 0));
                tab.dirty = false;
                tab.conflict_detected = false;
                tab.conflict_disk_content.clear();
                tab.disk_mtime_nanos = mtime_nanos;
                tab.disk_hash = hash;
                if tab.path == active_path {
                    store.tools().files().selected_file_dirty().set(false);
                    store
                        .tools()
                        .files()
                        .selected_file_disk_conflict()
                        .set(false);
                }
                saved_count += 1;
            }
        }
        store.tools().files().open_files().set(tabs);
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

    pub(super) fn resolve_workspace_file_conflict_with_ctx(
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
            if store.tools().files().selected_file_path().get_untracked() != rel_path {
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
        let mut tabs = store.tools().files().open_files().get_untracked();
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
            store.tools().files().open_files().set(tabs);
        }
        if store.tools().files().selected_file_path().get_untracked() == rel_path {
            store.tools().files().selected_file_content().set(content);
            store
                .tools()
                .files()
                .selected_file_truncated()
                .set(truncated);
            store.tools().files().selected_file_readonly().set(readonly);
            store.tools().files().selected_file_language().set(language);
            store.tools().files().selected_file_dirty().set(false);
            store
                .tools()
                .files()
                .selected_file_disk_conflict()
                .set(false);
        }
        self.show_toast(store, "info", format!("已加载磁盘最新内容：{rel_path}"));
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_workspace_file_disk_meta_updated(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        rel_path: &str,
        private: bool,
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
        if active_workspace_id(store) != project_id {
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
        let mut tabs = store.tools().files().open_files().get_untracked();
        if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
            tab.disk_mtime_nanos = mtime_nanos;
            tab.disk_hash = content_hash;
            tab.is_image = is_image;
            tab.private = private;
            tab.image_slot = image_slot.clone();
            tab.image_size = image_size;
            store.tools().files().open_files().set(tabs);
        }
        if store.tools().files().selected_file_path().get_untracked() == rel_path {
            store.tools().files().lsp_status_label().set(lsp_status);
            store.tools().files().selected_file_is_image().set(is_image);
            store
                .tools()
                .files()
                .selected_file_image_slot()
                .set(image_slot);
            store
                .tools()
                .files()
                .selected_file_image_size()
                .set(image_size);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_workspace_file_disk_conflict(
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
        if active_workspace_id(store) != project_id {
            return Ok(());
        }
        let mut tabs = store.tools().files().open_files().get_untracked();
        if let Some(tab) = tabs.iter_mut().find(|t| t.path == rel_path) {
            tab.conflict_detected = true;
            tab.conflict_disk_content = disk_content;
            tab.conflict_disk_mtime_nanos = disk_mtime_nanos;
            tab.conflict_disk_hash = disk_hash;
            store.tools().files().open_files().set(tabs);
        }
        if store.tools().files().selected_file_path().get_untracked() == rel_path {
            store
                .tools()
                .files()
                .selected_file_disk_conflict()
                .set(true);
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

    pub(super) fn reveal_in_file_manager(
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
}

pub(super) fn is_workspace_image_file(rel_path: &str) -> bool {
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

pub(super) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub(super) fn compute_workspace_file_mtime_and_hash(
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
        .take(HASHED_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    Ok((mtime_nanos, content_hash(&buf)))
}

const HASHED_BYTES: usize = 512 * 1024 + 1;

fn content_hash(bytes: &[u8]) -> u64 {
    fnv1a64(&bytes[..bytes.len().min(HASHED_BYTES)])
}

pub(super) fn read_workspace_image_payload(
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

pub(in crate::app) fn reveal_path_in_system_file_manager(path: &Path) -> Result<(), String> {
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

pub(super) fn run_workspace_content_search(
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

pub(in crate::app) fn project_workspace_root(project: &Project) -> Option<PathBuf> {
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

pub(in crate::app) const MAX_WORKSPACE_FILE_ENTRIES: usize = 5000;

pub(in crate::app) fn collect_workspace_files(root: &Path) -> Vec<WorkspaceFileEntryRow> {
    collect_workspace_files_with_truncated(root).0
}

pub(in crate::app) fn collect_workspace_files_with_truncated(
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
        && let Ok((raw_files, scan_truncated)) =
            sandbox.collect_workspace_files_bounded(MAX_WORKSPACE_FILE_ENTRIES, MAX_DEPTH)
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
        let mut truncated = scan_truncated;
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

pub(in crate::app) fn read_workspace_file_payload(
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
