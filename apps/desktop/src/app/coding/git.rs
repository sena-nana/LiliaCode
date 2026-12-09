use super::*;

impl LiliaDesktopApp {
    pub fn refresh_diff(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.refresh_diff_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn refresh_diff_with_ctx(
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

    pub(in crate::app) fn sync_git_passive(
        &self,
        store: Store<WorkbenchStore>,
        active_project_id: &str,
    ) -> Result<(), DesktopError> {
        let projects = self.harness_read().list_projects()?;
        self.sync_git_with_projects(store, &projects, active_project_id);
        Ok(())
    }

    pub(in crate::app) fn sync_git_with_projects(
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
                if !store.tools().git().diff_view_staged().get_untracked() {
                    let focus = store.shell().activity_focus_id().get_untracked();
                    if !focus.is_empty()
                        && store.tools().git().untracked_preview_path().get_untracked() != focus
                        && store
                            .tools()
                            .git()
                            .git_entries()
                            .get_untracked()
                            .iter()
                            .any(|e| e.bucket == "Untracked" && e.path == focus)
                        && let Some(root) = project_workspace_root(project)
                    {
                        let (lines, is_binary, truncated) =
                            read_untracked_preview_lines(&root, &focus);
                        store.tools().git().untracked_preview_path().set(focus);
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
                    }
                }
            }
            Err(err) => Self::clear_git_state(store, err),
        }
    }

    pub(super) fn apply_git_payload(store: Store<WorkbenchStore>, payload: GitRefreshPayload) {
        let upstream = payload.upstream.unwrap_or_default();
        if store.tools().git().git_upstream().get_untracked() != upstream {
            store.tools().git().git_upstream().set(upstream);
        }
        if store.tools().git().git_ahead().get_untracked() != payload.ahead {
            store.tools().git().git_ahead().set(payload.ahead);
        }
        if store.tools().git().git_behind().get_untracked() != payload.behind {
            store.tools().git().git_behind().set(payload.behind);
        }
        if store.tools().git().git_conflicts().get_untracked() != payload.conflicts {
            store.tools().git().git_conflicts().set(payload.conflicts);
        }
        if store.tools().git().git_branch_details().get_untracked() != payload.branch_details {
            store
                .tools()
                .git()
                .git_branch_details()
                .set(payload.branch_details);
        }
        if store.tools().git().git_remote_branches().get_untracked() != payload.remote_branches {
            store
                .tools()
                .git()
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
    pub(super) fn apply_git_state(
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
        if store.tools().git().git_is_repo().get_untracked() != is_repo {
            store.tools().git().git_is_repo().set(is_repo);
        }
        if store.tools().git().git_branch().get_untracked() != branch {
            store.tools().git().git_branch().set(branch);
        }
        if store.tools().git().git_branches().get_untracked() != branches {
            store.tools().git().git_branches().set(branches);
        }
        if !is_repo && store.tools().git().new_branch_form_open().get_untracked() {
            store.tools().git().new_branch_form_open().set(false);
            store
                .tools()
                .git()
                .draft_new_branch_name()
                .set(String::new());
        }
        if store.tools().git().git_status_summary().get_untracked() != summary {
            store.tools().git().git_status_summary().set(summary);
        }
        if store.tools().git().git_diff_truncated().get_untracked() != truncated {
            store.tools().git().git_diff_truncated().set(truncated);
        }
        if store.tools().git().git_entries().get_untracked() != entries {
            store.tools().git().git_entries().set(entries);
        }
        if store.tools().git().diff_files().get_untracked() != files {
            store.tools().git().diff_files().set(files);
        }
        if store.tools().git().staged_diff_truncated().get_untracked() != staged_truncated {
            store
                .tools()
                .git()
                .staged_diff_truncated()
                .set(staged_truncated);
        }
        if store.tools().git().staged_diff_files().get_untracked() != staged_files {
            store.tools().git().staged_diff_files().set(staged_files);
        }
        let preview_path = store.tools().git().untracked_preview_path().get_untracked();
        if !preview_path.is_empty() {
            let still_untracked = store
                .tools()
                .git()
                .git_entries()
                .get_untracked()
                .iter()
                .any(|e| e.bucket == "Untracked" && e.path == preview_path);
            if !still_untracked {
                store
                    .tools()
                    .git()
                    .untracked_preview_path()
                    .set(String::new());
                store
                    .tools()
                    .git()
                    .untracked_preview_lines()
                    .set(Vec::new());
                store.tools().git().untracked_preview_binary().set(false);
                store.tools().git().untracked_preview_truncated().set(false);
            }
        }
    }

    pub(super) fn clear_git_state(store: Store<WorkbenchStore>, summary: String) {
        if !store
            .tools()
            .git()
            .git_upstream()
            .get_untracked()
            .is_empty()
        {
            store.tools().git().git_upstream().set(String::new());
        }
        store.tools().git().git_ahead().set(0);
        store.tools().git().git_behind().set(0);
        if !store
            .tools()
            .git()
            .git_conflicts()
            .get_untracked()
            .is_empty()
        {
            store.tools().git().git_conflicts().set(Vec::new());
        }
        if !store
            .tools()
            .git()
            .git_branch_details()
            .get_untracked()
            .is_empty()
        {
            store.tools().git().git_branch_details().set(Vec::new());
        }
        if !store
            .tools()
            .git()
            .git_remote_branches()
            .get_untracked()
            .is_empty()
        {
            store.tools().git().git_remote_branches().set(Vec::new());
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

    pub fn toggle_new_branch_form(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let next = !store.tools().git().new_branch_form_open().get_untracked();
        store.tools().git().new_branch_form_open().set(next);
        if !next {
            store
                .tools()
                .git()
                .draft_new_branch_name()
                .set(String::new());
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

    pub(in crate::app) fn git_checkout_branch_with_ctx(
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
        let open_clean_path = (!store.tools().files().selected_file_dirty().get_untracked())
            .then(|| store.tools().files().selected_file_path().get_untracked())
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
            store
                .tools()
                .git()
                .draft_new_branch_name()
                .set(String::new());
            store.tools().git().new_branch_form_open().set(false);
        }
        self.sync_git_passive(store, project_id.as_str())?;
        self.refresh_workspace_files_in_store(store)?;
        self.show_toast(store, "success", toast_msg);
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
        store.tools().git().diff_view_staged().set(staged);
        self.refresh_diff_with_ctx(window_id, cx, None)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn run_git_action(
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

    pub(in crate::app) fn git_stage_file_with_ctx(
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

    pub(in crate::app) fn git_unstage_file_with_ctx(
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

    pub(in crate::app) fn git_stage_hunk_with_ctx(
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

    pub(in crate::app) fn git_unstage_hunk_with_ctx(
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
        store.tools().git().untracked_preview_path().set(trimmed);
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
        Ok(())
    }

    pub fn git_commit_changes(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.git_commit_changes_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn git_commit_changes_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let message = store.tools().git().draft_commit_message().get_untracked();
        if message.trim().is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "请输入提交说明",
            ))));
        }
        let amend = store.tools().git().git_commit_amend().get_untracked();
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
        store
            .tools()
            .git()
            .draft_commit_message()
            .set(String::new());
        store.tools().git().git_commit_amend().set(false);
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

    pub(super) fn auto_load_focused_untracked_preview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.tools().git().diff_view_staged().get_untracked() {
            return Ok(());
        }
        let focus = store.shell().activity_focus_id().get_untracked();
        if focus.is_empty() || store.tools().git().untracked_preview_path().get_untracked() == focus
        {
            return Ok(());
        }
        let is_untracked = store
            .tools()
            .git()
            .git_entries()
            .get_untracked()
            .iter()
            .any(|e| e.bucket == "Untracked" && e.path == focus);
        if is_untracked {
            self.load_untracked_diff_preview_with_ctx(window_id, cx, context, &focus)?;
        }
        Ok(())
    }

    pub(super) fn git_transfer_action_with_ctx(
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

    pub(super) fn git_stash_push_with_ctx(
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

    pub(super) fn git_stash_pop_with_ctx(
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

    pub(super) fn git_stash_apply_with_ctx(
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

    pub(super) fn git_stash_drop_with_ctx(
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

    pub(super) fn run_git_stash_action_seq(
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
        store.tools().git().git_stashes().set(stashes);
        self.show_toast(store, toast_tone, toast_msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn refresh_git_stashes_with_ctx(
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
            store.tools().git().git_stashes().set(Vec::new());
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
        store.tools().git().git_stashes().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn refresh_git_log_with_ctx(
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
            store.tools().git().git_log_entries().set(Vec::new());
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
        store.tools().git().git_log_entries().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn refresh_git_worktrees_with_ctx(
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
            store.tools().git().git_worktrees().set(Vec::new());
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
        store.tools().git().git_worktrees().set(rows);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn git_worktree_add_with_ctx(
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
        store.tools().git().draft_worktree_path().set(String::new());
        store
            .tools()
            .git()
            .draft_worktree_branch()
            .set(String::new());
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

    pub(super) fn git_worktree_remove_with_ctx(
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
            .git()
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

    pub(super) fn run_git_worktree_action_seq(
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
        store.tools().git().git_worktrees().set(worktrees);
        self.show_toast(store, toast_tone, toast_msg);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn expand_full_diff_with_ctx(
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
        Ok(())
    }

    pub(super) fn inspect_git_commit_with_ctx(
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
        store
            .tools()
            .git()
            .git_commit_preview_hash()
            .set(hash_owned);
        store.tools().git().git_commit_preview_text().set(content);
        store
            .tools()
            .git()
            .git_commit_preview_truncated()
            .set(truncated);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn git_generate_commit_message_with_ctx(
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
        store.tools().git().git_commit_generating().set(true);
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

    pub(super) fn git_push_with_upstream_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let branch = store.tools().git().git_branch().get_untracked();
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

    pub(super) fn git_resolve_conflict_with_ctx(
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

    pub(super) fn git_merge_abort_with_ctx(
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

    pub(super) fn git_rebase_continue_with_ctx(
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

    pub(super) fn git_delete_branch_with_ctx(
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

    pub(super) fn git_checkout_remote_branch_with_ctx(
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

    pub(super) fn git_stash_show_with_ctx(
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
        store.tools().git().git_stash_preview_ref().set(stash_ref);
        store.tools().git().git_stash_preview_files().set(files);
        store
            .tools()
            .git()
            .git_stash_preview_truncated()
            .set(diff.truncated || capped);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn confirm_git_inline_action_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let kind = store
            .tools()
            .git()
            .pending_git_confirm_kind()
            .get_untracked();
        let target = store
            .tools()
            .git()
            .pending_git_confirm_target()
            .get_untracked();
        store
            .tools()
            .git()
            .pending_git_confirm_kind()
            .set(String::new());
        store
            .tools()
            .git()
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

pub(super) fn load_git_stash_rows(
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

pub(super) fn load_git_worktree_rows(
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

pub(super) fn prepare_commit_message_request(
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

pub(super) fn execute_commit_message_summary(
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

pub(super) fn format_diff_for_commit_prompt(diff: &GitDiffResult) -> String {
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

pub(super) fn format_git_transfer_toast(op: &str, summary: &str) -> String {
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

pub(in crate::app) fn compute_git_refresh_payload(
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
