use std::io::Read;
use std::path::{Component, Path, PathBuf};

use lilia_harness::{HarnessError, Project, ProjectId, WorkspaceSandbox};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::{Store, StorePath};
use nana_ui_platform::WindowId;

use crate::store::{
    DiffFileRow, GitStatusEntryRow, LspDiagnosticRow, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkspaceFileEntryRow, diff_file_rows_from_result, git_status_entries_from_snapshot,
    git_status_summary_text,
};
use crate::view::DesktopMessage;

use super::{DesktopError, LiliaDesktopApp, has_bound_workspace};

impl LiliaDesktopApp {
    pub fn refresh_diff(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = store.active_project_id().get_untracked();
        if project_id.is_empty() {
            Self::clear_git_state(store, String::from("请选择包含工作区的项目以查看差异"));
            store
                .status_text()
                .set(String::from("未选择项目，无法刷新差异"));
            cx.flush_reactive()?;
            return Ok(());
        }

        let parsed_project = ProjectId::new(&project_id).map_err(HarnessError::from)?;
        match (
            self.harness.workspace_git_status(&parsed_project),
            self.harness.workspace_git_diff_unstaged(&parsed_project),
        ) {
            (Ok(snapshot), Ok(diff)) => {
                let summary = git_status_summary_text(&snapshot);
                let branch = snapshot.branch.clone().unwrap_or_default();
                let entries = git_status_entries_from_snapshot(&snapshot);
                let files = diff_file_rows_from_result(&diff);
                let (staged_files, staged_truncated) = self
                    .harness
                    .workspace_git_diff_staged(&parsed_project)
                    .map(|d| (diff_file_rows_from_result(&d), d.truncated))
                    .unwrap_or_default();
                Self::apply_git_state(
                    store,
                    snapshot.is_git_repo,
                    branch,
                    summary.clone(),
                    diff.truncated,
                    entries,
                    files,
                    staged_truncated,
                    staged_files,
                );
                Self::sync_overview_auto_expand(store, false);
                store.status_text().set(summary);
                cx.flush_reactive()?;
                Ok(())
            }
            (Err(err), _) | (_, Err(err)) => {
                Self::clear_git_state(store, err.to_string());
                let desktop_err = DesktopError::Harness(err);
                store.status_text().set(desktop_err.to_string());
                cx.flush_reactive()?;
                Err(desktop_err)
            }
        }
    }

    pub fn refresh_workspace_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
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
        const MAX_FILE_EDIT_BYTES: usize = 512 * 1024;

        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = rel_path.trim();
        if trimmed.is_empty() {
            store.selected_file_path().set(String::new());
            store.selected_file_content().set(String::new());
            store.selected_file_truncated().set(false);
            store.selected_file_dirty().set(false);
            store.selected_file_readonly().set(false);
            store.selected_file_language().set(String::new());
            cx.flush_reactive()?;
            return Ok(());
        }

        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let Some(target) = resolve_bounded_workspace_path(&root, trimmed) else {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "不允许访问工作区外路径: {trimmed}"
            ))));
        };

        if target.is_dir() {
            store.selected_file_path().set(trimmed.to_owned());
            store.selected_file_content().set(String::new());
            store.selected_file_truncated().set(false);
            store.selected_file_dirty().set(false);
            store.selected_file_readonly().set(true);
            store.selected_file_language().set(String::new());
            cx.flush_reactive()?;
            return Ok(());
        }

        let file = std::fs::File::open(&target).map_err(|err| {
            DesktopError::Harness(HarnessError::Agent(format!(
                "无法读取文件 {trimmed}: {err}"
            )))
        })?;
        let mut buf = Vec::with_capacity(MAX_FILE_EDIT_BYTES.min(8192));
        file.take((MAX_FILE_EDIT_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|err| {
                DesktopError::Harness(HarnessError::Agent(format!(
                    "读取文件失败 {trimmed}: {err}"
                )))
            })?;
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

        store.selected_file_path().set(trimmed.to_owned());
        store.selected_file_content().set(content);
        store.selected_file_truncated().set(truncated);
        store.selected_file_dirty().set(false);
        store.selected_file_readonly().set(is_binary || truncated);
        store.selected_file_language().set(lang);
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
        let next = !session.store.diff_split_layout().get_untracked();
        session.store.diff_split_layout().set(next);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn sync_git_passive(
        &self,
        store: Store<WorkbenchStore>,
        active_project_id: &str,
    ) -> Result<(), DesktopError> {
        let projects = self.harness.list_projects()?;
        self.sync_git_with_projects(store, &projects, active_project_id);
        Ok(())
    }

    pub(super) fn active_workspace_root(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<Option<PathBuf>, DesktopError> {
        let active_project_id = store.active_project_id().get_untracked();
        if active_project_id.is_empty() {
            return Ok(None);
        }
        let projects = self.harness.list_projects()?;
        Ok(projects
            .iter()
            .find(|project| project.id.as_str() == active_project_id)
            .and_then(project_workspace_root))
    }

    pub(super) fn refresh_workspace_files_in_store(
        &self,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        let projects = self.harness.list_projects()?;
        let active_project_id = store.active_project_id().get_untracked();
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
        if store.workspace_files().get_untracked() != entries {
            store.workspace_files().set(entries);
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
                String::from("Select a project with a workspace to inspect git status"),
            );
            return;
        };
        if !has_bound_workspace(project) {
            Self::clear_git_state(
                store,
                String::from("Selected project has no bound workspace path"),
            );
            return;
        }
        match (
            self.harness.workspace_git_status(&project.id),
            self.harness.workspace_git_diff_unstaged(&project.id),
        ) {
            (Ok(snapshot), Ok(diff)) => {
                let summary = git_status_summary_text(&snapshot);
                let branch = snapshot.branch.clone().unwrap_or_default();
                let entries = git_status_entries_from_snapshot(&snapshot);
                let files = diff_file_rows_from_result(&diff);
                let (staged_files, staged_truncated) = self
                    .harness
                    .workspace_git_diff_staged(&project.id)
                    .map(|d| (diff_file_rows_from_result(&d), d.truncated))
                    .unwrap_or_default();
                Self::apply_git_state(
                    store,
                    snapshot.is_git_repo,
                    branch,
                    summary,
                    diff.truncated,
                    entries,
                    files,
                    staged_truncated,
                    staged_files,
                );
            }
            (Err(err), _) | (_, Err(err)) => {
                Self::clear_git_state(store, err.to_string());
            }
        }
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
        if store.git_is_repo().get_untracked() != is_repo {
            store.git_is_repo().set(is_repo);
        }
        if store.git_branch().get_untracked() != branch {
            store.git_branch().set(branch);
        }
        if store.git_status_summary().get_untracked() != summary {
            store.git_status_summary().set(summary);
        }
        if store.git_diff_truncated().get_untracked() != truncated {
            store.git_diff_truncated().set(truncated);
        }
        if store.git_entries().get_untracked() != entries {
            store.git_entries().set(entries);
        }
        if store.diff_files().get_untracked() != files {
            store.diff_files().set(files);
        }
        if store.staged_diff_truncated().get_untracked() != staged_truncated {
            store.staged_diff_truncated().set(staged_truncated);
        }
        if store.staged_diff_files().get_untracked() != staged_files {
            store.staged_diff_files().set(staged_files);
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
        if !store.selected_file_path().get_untracked().is_empty()
            && !store.selected_file_readonly().get_untracked()
            && !store.selected_file_dirty().get_untracked()
        {
            store.selected_file_dirty().set(true);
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
        let rel_path = store.selected_file_path().get_untracked();
        if rel_path.trim().is_empty() || store.selected_file_readonly().get_untracked() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "未绑定项目工作区，无法保存文件",
            ))));
        };
        let sandbox = WorkspaceSandbox::new(&root)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        let content = store.selected_file_content().get_untracked();
        sandbox
            .write_atomic(&rel_path, content.as_bytes())
            .map_err(|err| {
                DesktopError::Harness(HarnessError::Agent(format!(
                    "保存文件失败 {rel_path}: {err}"
                )))
            })?;
        store.selected_file_dirty().set(false);
        let active_project = store.active_project_id().get_untracked();
        if let Some(ctx) = context
            && !active_project.is_empty()
        {
            let lsp_manager = self.harness.lsp_manager();
            let dispatch_ctx = ctx.clone();
            let bg_project = active_project.clone();
            let bg_rel = rel_path.clone();
            std::thread::spawn(move || {
                let _ = lsp_manager.notify_document_saved(&sandbox, &bg_rel);
                if let Ok(files) = lsp_manager.diagnostics(&sandbox, Some(&bg_rel)) {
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
                            if rows.len() >= 100 {
                                break;
                            }
                        }
                        if rows.len() >= 100 {
                            break;
                        }
                    }
                    dispatch_ctx.dispatch(DesktopMessage::LspDiagnosticsUpdated {
                        project_id: bg_project,
                        diagnostics: rows,
                    });
                }
            });
        } else if let Ok(project_id) = ProjectId::new(&active_project) {
            let _ = self
                .harness
                .notify_project_file_saved(&project_id, &rel_path);
        }
        let _ = self.sync_git_passive(store, &active_project);
        let msg = format!("已保存文件：{rel_path}");
        store.status_text().set(msg.clone());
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
        if store.active_project_id().get_untracked() == project_id
            && store.lsp_diagnostics().get_untracked() != diagnostics
        {
            store.lsp_diagnostics().set(diagnostics);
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
        let next = !store.new_file_form_open().get_untracked();
        store.new_file_form_open().set(next);
        if !next {
            store.draft_new_file_path().set(String::new());
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn create_workspace_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let raw = store.draft_new_file_path().get_untracked();
        let rel_path = raw.trim().replace('\\', "/");
        if rel_path.is_empty()
            || rel_path.starts_with('/')
            || Path::new(&rel_path).components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入合法的工作区相对文件路径",
            ))));
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请先打开一个本地项目工作区",
            ))));
        };
        let sandbox = WorkspaceSandbox::new(&root)
            .map_err(|err| DesktopError::Harness(HarnessError::Agent(err.to_string())))?;
        if sandbox.resolve_existing(&rel_path).is_ok() {
            return Err(DesktopError::Harness(HarnessError::Agent(format!(
                "文件已存在：{rel_path}"
            ))));
        }
        sandbox.write_atomic(&rel_path, b"").map_err(|err| {
            DesktopError::Harness(HarnessError::Agent(format!("创建文件失败: {err}")))
        })?;
        store.draft_new_file_path().set(String::new());
        store.new_file_form_open().set(false);
        self.refresh_workspace_files_in_store(store)?;
        let active_project = store.active_project_id().get_untracked();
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
        let trimmed = rel_path.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "未绑定项目工作区",
            ))));
        };
        let Some(target) = resolve_bounded_workspace_path(&root, trimmed) else {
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
        if store.selected_file_path().get_untracked() == trimmed {
            store.selected_file_path().set(String::new());
            store.selected_file_content().set(String::new());
            store.selected_file_dirty().set(false);
            store.selected_file_readonly().set(false);
            store.selected_file_truncated().set(false);
            store.selected_file_language().set(String::new());
        }
        self.refresh_workspace_files_in_store(store)?;
        let active_project = store.active_project_id().get_untracked();
        let _ = self.sync_git_passive(store, &active_project);
        let msg = format!("已删除文件：{trimmed}");
        store.status_text().set(msg.clone());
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
        store.diff_view_staged().set(staged);
        let active_project = store.active_project_id().get_untracked();
        let _ = self.sync_git_passive(store, &active_project);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_stage_file(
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
        self.harness.workspace_git_stage_file(&project_id, path)?;
        self.sync_git_passive(store, project_id.as_str())?;
        self.show_toast(store, "success", format!("已暂存文件：{path}"));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_unstage_file(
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
        self.harness.workspace_git_unstage_file(&project_id, path)?;
        self.sync_git_passive(store, project_id.as_str())?;
        self.show_toast(store, "info", format!("已取消暂存：{path}"));
        cx.flush_reactive()?;
        Ok(())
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
        self.harness.workspace_git_discard_file(&project_id, path)?;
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
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_project_id_parsed(store)?;
        self.harness
            .workspace_git_stage_hunk(&project_id, path, hunk_index)?;
        self.sync_git_passive(store, project_id.as_str())?;
        self.show_toast(
            store,
            "success",
            format!("已暂存 {path} 变更块 #{}", hunk_index + 1),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_unstage_hunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_project_id_parsed(store)?;
        self.harness
            .workspace_git_unstage_hunk(&project_id, path, hunk_index)?;
        self.sync_git_passive(store, project_id.as_str())?;
        self.show_toast(
            store,
            "info",
            format!("已取消暂存 {path} 变更块 #{}", hunk_index + 1),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_revert_hunk(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        hunk_index: usize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = self.active_project_id_parsed(store)?;
        self.harness
            .workspace_git_revert_hunk(&project_id, path, hunk_index)?;
        self.sync_git_passive(store, project_id.as_str())?;
        self.show_toast(
            store,
            "info",
            format!("已还原 {path} 变更块 #{}", hunk_index + 1),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn git_commit_changes(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let message = store.draft_commit_message().get_untracked();
        if message.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入提交说明",
            ))));
        }
        let project_id = self.active_project_id_parsed(store)?;
        let committed = self
            .harness
            .workspace_git_commit(&project_id, message.trim())?;
        store.draft_commit_message().set(String::new());
        self.sync_git_passive(store, project_id.as_str())?;
        let short_hash: String = committed.commit_hash.chars().take(8).collect();
        let note = format!("提交成功 ({short_hash})：{}", committed.summary);
        store.status_text().set(note.clone());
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

pub(super) fn resolve_bounded_workspace_path(root: &Path, rel_path: &str) -> Option<PathBuf> {
    let candidate = Path::new(rel_path);
    if candidate.is_absolute() {
        return None;
    }
    let mut joined = root.to_path_buf();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => joined.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_target = std::fs::canonicalize(&joined).ok()?;
    if canonical_target.starts_with(&canonical_root) {
        Some(canonical_target)
    } else {
        None
    }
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
