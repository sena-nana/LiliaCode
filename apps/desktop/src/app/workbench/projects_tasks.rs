use super::*;

impl LiliaDesktopApp {
    pub fn start_rename_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_name = store
            .shell()
            .projects()
            .get_untracked()
            .into_iter()
            .find(|p| p.id == project_id)
            .map(|p| p.name)
            .unwrap_or_default();
        store.shell().renaming_task_id().set(String::new());
        store
            .shell()
            .renaming_project_id()
            .set(project_id.to_owned());
        store.shell().rename_draft().set(current_name);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn start_rename_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_title = store
            .shell()
            .tasks()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == task_id)
            .map(|t| t.title)
            .unwrap_or_default();
        store.shell().renaming_project_id().set(String::new());
        store.shell().renaming_task_id().set(task_id.to_owned());
        store.shell().rename_draft().set(current_title);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_rename(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.shell().renaming_project_id().set(String::new());
        store.shell().renaming_task_id().set(String::new());
        store.shell().rename_draft().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn commit_rename(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let project_id = store.shell().renaming_project_id().get_untracked();
        let task_id = store.shell().renaming_task_id().get_untracked();
        let draft = store.shell().rename_draft().get_untracked();
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            return self.cancel_rename(window_id, cx);
        }

        if !project_id.is_empty() {
            let pid = ProjectId::new(&project_id).map_err(HarnessError::from)?;
            let _ = self.harness_read().rename_project(&pid, trimmed)?;
        } else if !task_id.is_empty() {
            let tid = TaskId::new(&task_id).map_err(HarnessError::from)?;
            let _ = self.harness_read().rename_task(&tid, trimmed)?;
        }
        store.shell().renaming_project_id().set(String::new());
        store.shell().renaming_task_id().set(String::new());
        store.shell().rename_draft().set(String::new());

        let active_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
        self.sync_store_from_harness(
            store,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            (!active_task.is_empty()).then_some(active_task.as_str()),
            None,
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn delete_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let pid = ProjectId::new(project_id).map_err(HarnessError::from)?;
        self.harness_read().delete_project(&pid)?;

        let active_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
        let preferred_project = (active_project != project_id && !active_project.is_empty())
            .then_some(active_project.as_str());
        self.sync_store_from_harness(
            store,
            preferred_project,
            (!active_task.is_empty()).then_some(active_task.as_str()),
            Some(format!("已删除项目 `{project_id}`")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "info", "已删除项目");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn delete_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let tid = TaskId::new(task_id).map_err(HarnessError::from)?;
        let _ = self.harness_read().interrupt_task(&tid);
        self.harness_read().delete_task(&tid)?;
        self.persistence.remove_task_draft(task_id);
        self.composer.pre_edit_drafts.remove(task_id);
        self.persistence.queued_prompts_mut().remove(task_id);
        let mut pinned = store.shell().pinned_task_ids().get_untracked();
        if pinned.iter().any(|id| id == task_id) {
            pinned.retain(|id| id != task_id);
            store.shell().pinned_task_ids().set(pinned.clone());
        }
        let mut archived = store.shell().archived_task_ids().get_untracked();
        if archived.iter().any(|id| id == task_id) {
            archived.retain(|id| id != task_id);
            store.shell().archived_task_ids().set(archived.clone());
        }
        self.persistence.update_layout_prefs(
            |prefs| {
                prefs.pinned_task_ids = pinned;
                prefs.archived_task_ids = archived;
            },
            false,
            false,
        );
        self.persist_workspace_layout_prefs(window_id);

        let mut gen_ids = store
            .conversation()
            .live()
            .generating_task_ids()
            .get_untracked();
        if gen_ids.iter().any(|id| id == task_id) {
            gen_ids.retain(|id| id != task_id);
            store
                .conversation()
                .live()
                .generating_task_ids()
                .set(gen_ids);
        }
        let mut streams = store.conversation().live().live_streams().get_untracked();
        if streams.remove(task_id).is_some() {
            store.conversation().live().live_streams().set(streams);
        }
        let mut unread = store
            .conversation()
            .live()
            .unread_task_ids()
            .get_untracked();
        if unread.iter().any(|id| id == task_id) {
            unread.retain(|id| id != task_id);
            store.conversation().live().unread_task_ids().set(unread);
        }
        let active_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
        let preferred_task =
            (active_task != task_id && !active_task.is_empty()).then_some(active_task.as_str());
        self.sync_store_from_harness(
            store,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            preferred_task,
            Some(format!("已删除会话 `{task_id}`")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "info", "已删除会话");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn select_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_task = store.shell().active_task_id().get_untracked();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.spawn_load_task_selection(
                dispatch_ctx,
                Some(project_id.to_owned()),
                None,
                Some(current_task),
            );
            return Ok(());
        }
        let tasks = self.harness_read().list_tasks()?;
        let keep_current = tasks.iter().any(|task| {
            task.id.as_str() == current_task
                && task
                    .project_id
                    .as_ref()
                    .is_some_and(|pid| pid.as_str() == project_id)
        });
        let next_task = if keep_current {
            Some(current_task)
        } else {
            tasks
                .iter()
                .find(|task| {
                    task.project_id
                        .as_ref()
                        .is_some_and(|pid| pid.as_str() == project_id)
                })
                .map(|task| task.id.as_str().to_owned())
        };
        self.sync_store_from_harness(
            store,
            Some(project_id),
            next_task.as_deref(),
            Some(String::from("已切换项目")),
        )?;
        self.refresh_global_pending_interactions(window_id, None);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn select_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.spawn_load_task_selection(dispatch_ctx, None, Some(task_id.to_owned()), None);
            return Ok(());
        }
        let tasks = self.harness_read().list_tasks()?;
        let project_id = tasks
            .iter()
            .find(|task| task.id.as_str() == task_id)
            .and_then(|task| task.project_id.as_ref())
            .map(|id| id.as_str().to_owned());
        self.sync_store_from_harness(
            store,
            project_id.as_deref(),
            Some(task_id),
            Some(String::from("已切换会话")),
        )?;
        self.refresh_global_pending_interactions(window_id, None);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_project_folder(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
    ) -> Result<(), DesktopError> {
        self.open_project_folder_with_new_task(window_id, cx, path, None, None)
    }

    pub(super) fn open_project_folder_with_new_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        pending_new_task_title: Option<String>,
        pending_prompt: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "项目目录路径不能为空",
            ))));
        }

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let harness = self.harness_arc();
            let trimmed_owned = trimmed.to_owned();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let res = open_project_folder_blocking(&guard, &trimmed_owned);
                drop(guard);
                dispatch_ctx.dispatch(
                    ShellMsg::ProjectFolderOpened {
                        result: res,
                        pending_new_task_title,
                        pending_prompt,
                    }
                    .into(),
                );
            });
            return Ok(());
        }

        let guard = self.harness_read();
        let project_id = open_project_folder_blocking(&guard, trimmed)
            .map_err(|msg| DesktopError::Harness(HarnessError::Agent(msg)))?;
        let tasks = guard.list_tasks()?;
        drop(guard);

        if let Some(title) = pending_new_task_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.create_launch_task_in_project(window_id, cx, &project_id, title)?;
            if let Some(prompt) = pending_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.composer
                    .pending_cli_prompts
                    .push_back(prompt.to_owned());
            }
            return Ok(());
        }

        if let Some(prompt) = pending_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.composer
                .pending_cli_prompts
                .push_back(prompt.to_owned());
        }

        let next_task = tasks
            .iter()
            .find(|task| {
                task.project_id
                    .as_ref()
                    .is_some_and(|pid| pid.as_str() == project_id)
            })
            .map(|task| task.id.as_str().to_owned());

        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        self.sync_store_from_harness(
            store,
            Some(&project_id),
            next_task.as_deref(),
            Some(String::from("已打开项目")),
        )?;
        self.sync_workspace_tree_for_project(window_id, None, true)?;
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "success", "已打开项目");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub(super) fn create_launch_task_in_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        title: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let target_project = self.resolve_existing_project(project_id)?;
        let created = self
            .harness_read()
            .create_task(target_project.as_ref().map(|p| &p.id), title)?;
        let _ = self.harness_read().ensure_task_session(&created.id)?;
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let resolved_project_id = target_project
            .as_ref()
            .map(|p| p.id.as_str().to_owned())
            .unwrap_or_default();
        self.sync_store_from_harness(
            store,
            (!resolved_project_id.is_empty()).then_some(resolved_project_id.as_str()),
            Some(created.id.as_str()),
            Some(format!("已创建任务：{title}")),
        )?;
        self.show_toast(store, "success", format!("已创建任务：{title}"));
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        self.focus_composer(window_id, cx);
        Ok(())
    }

    pub fn new_task_in_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let (resolved_project_id, task_id, title, _created_default) =
            self.create_bound_task(project_id)?;
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        if !store.shell().activity_focus_id().get_untracked().is_empty() {
            store.shell().activity_focus_id().set(String::new());
        }
        self.sync_store_from_harness(
            store,
            (!resolved_project_id.is_empty()).then_some(resolved_project_id.as_str()),
            Some(&task_id),
            Some(format!("已新建会话 {title}")),
        )?;
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.focus_composer(window_id, cx);
        Ok(())
    }

    pub fn toggle_project_collapse(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mut collapsed = store.shell().collapsed_project_ids().get_untracked();
        if collapsed.iter().any(|id| id == project_id) {
            collapsed.retain(|id| id != project_id);
        } else {
            collapsed.push(project_id.to_owned());
        }
        self.persistence.update_layout_prefs(
            |prefs| prefs.collapsed_project_ids = collapsed.clone(),
            false,
            false,
        );
        store.shell().collapsed_project_ids().set(collapsed);
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_pin_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_task = TaskId::new(task_id).map_err(HarnessError::from)?;
        let mut pinned = store.shell().pinned_task_ids().get_untracked();
        let now_pinned = !pinned.iter().any(|id| id == task_id);
        self.harness_read()
            .product_store()
            .set_task_pinned(&parsed_task, now_pinned)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        if now_pinned {
            pinned.push(task_id.to_owned());
        } else {
            pinned.retain(|id| id != task_id);
        }
        self.persistence.update_layout_prefs(
            |prefs| prefs.pinned_task_ids = pinned.clone(),
            false,
            false,
        );
        store.shell().pinned_task_ids().set(pinned);
        self.persist_workspace_layout_prefs(window_id);
        self.show_toast(
            store,
            "info",
            if now_pinned {
                "已置顶会话"
            } else {
                "已取消置顶"
            },
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_archive_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_task = TaskId::new(task_id).map_err(HarnessError::from)?;
        let mut archived = store.shell().archived_task_ids().get_untracked();
        let now_archived = !archived.iter().any(|id| id == task_id);
        self.harness_read()
            .product_store()
            .set_task_archived(&parsed_task, now_archived)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        if now_archived {
            let _ = self
                .harness_read()
                .product_store()
                .set_task_pinned(&parsed_task, false);
            archived.push(task_id.to_owned());
            let mut pinned = store.shell().pinned_task_ids().get_untracked();
            if pinned.iter().any(|id| id == task_id) {
                pinned.retain(|id| id != task_id);
                store.shell().pinned_task_ids().set(pinned.clone());
            }
            self.persistence.update_layout_prefs(
                |prefs| prefs.pinned_task_ids = pinned,
                false,
                false,
            );
        } else {
            archived.retain(|id| id != task_id);
        }
        self.persistence.update_layout_prefs(
            |prefs| prefs.archived_task_ids = archived.clone(),
            false,
            false,
        );
        store.shell().archived_task_ids().set(archived);
        self.persist_workspace_layout_prefs(window_id);
        self.show_toast(
            store,
            "info",
            if now_archived {
                "已归档会话"
            } else {
                "已取消归档"
            },
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_pin_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_pid = ProjectId::new(project_id).map_err(HarnessError::from)?;
        let mut project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let now_pinned = !project.pinned;
        project.pinned = now_pinned;
        project.revision = project.revision.next();
        self.harness_read()
            .product_store()
            .upsert_project(&project)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let mut pinned = store.shell().pinned_project_ids().get_untracked();
        if now_pinned {
            if !pinned.iter().any(|id| id == project_id) {
                pinned.push(project_id.to_owned());
            }
        } else {
            pinned.retain(|id| id != project_id);
        }
        store.shell().pinned_project_ids().set(pinned);
        self.show_toast(
            store,
            "info",
            if now_pinned {
                "已置顶项目"
            } else {
                "已取消置顶项目"
            },
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_archive_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_pid = ProjectId::new(project_id).map_err(HarnessError::from)?;
        let mut project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let now_archived = project.archive != ProjectArchiveState::Archived;
        project.archive = if now_archived {
            ProjectArchiveState::Archived
        } else {
            ProjectArchiveState::Active
        };
        if now_archived {
            project.pinned = false;
        }
        project.revision = project.revision.next();
        self.harness_read()
            .product_store()
            .upsert_project(&project)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let mut archived = store.shell().archived_project_ids().get_untracked();
        if now_archived {
            if !archived.iter().any(|id| id == project_id) {
                archived.push(project_id.to_owned());
            }
            let mut pinned = store.shell().pinned_project_ids().get_untracked();
            pinned.retain(|id| id != project_id);
            store.shell().pinned_project_ids().set(pinned);
        } else {
            archived.retain(|id| id != project_id);
        }
        store.shell().archived_project_ids().set(archived);
        self.show_toast(
            store,
            "info",
            if now_archived {
                "已归档项目"
            } else {
                "已取消归档项目"
            },
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn move_task_to_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        target_project_id: Option<&str>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_task = TaskId::new(task_id).map_err(HarnessError::from)?;
        let parsed_pid = target_project_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ProjectId::new)
            .transpose()
            .map_err(HarnessError::from)?;
        self.harness_read()
            .product_store()
            .move_task_project(&parsed_task, parsed_pid.as_ref())
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let active_task = store.shell().active_task_id().get_untracked();
        let next_pref_proj = if active_task == task_id {
            parsed_pid.as_ref().map(|p| p.as_str().to_owned())
        } else {
            let cur = store.shell().active_project_id().get_untracked();
            (!cur.is_empty()).then_some(cur)
        };
        self.sync_store_from_harness(
            store,
            next_pref_proj.as_deref(),
            (!active_task.is_empty()).then_some(active_task.as_str()),
            None,
        )?;
        self.show_toast(
            store,
            "success",
            if parsed_pid.is_some() {
                "已将会话移动到目标项目"
            } else {
                "已将会话移至临时对话"
            },
        );
        self.sync_breadcrumb(window_id, cx)?;
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn apply_pending_cli_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        prompt: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_task = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &active_task) {
            return Ok(());
        }
        if let Some(idx) = self
            .composer
            .pending_cli_prompts
            .iter()
            .position(|p| p == prompt)
        {
            self.composer.pending_cli_prompts.remove(idx);
        }
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let provider_ready = self.harness_read().has_registered_provider();
        if provider_ready {
            store.settings().provider_ready().set(true);
            if let Some(ctx) = self.dispatch_context_for(window_id, context) {
                self.start_async_submit_prompt(
                    window_id,
                    cx,
                    &ctx,
                    Some(trimmed.to_owned()),
                    false,
                )?;
            } else {
                self.set_active_draft_prompt(window_id, cx, trimmed.to_owned());
                self.submit_prompt(window_id, cx)?;
            }
        } else {
            self.set_active_draft_prompt(window_id, cx, trimmed.to_owned());
            self.show_toast(store, "info", "已填入启动提示词，请配置模型服务后发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(super) fn resume_interrupted_task(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        self.select_task(window_id, cx, task_id)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let mut remaining = store.shell().interrupted_tasks().get_untracked();
        remaining.retain(|t| t.task_id != task_id);
        store.shell().interrupted_tasks().set(remaining);
        if let Some(ctx) = self.dispatch_context_for(window_id, context) {
            let has_provider = self.harness_read().has_registered_provider();
            if has_provider
                && let Ok(parsed_task) = TaskId::new(task_id)
                && self
                    .harness_read()
                    .task_messages(&parsed_task)
                    .is_ok_and(|msgs| {
                        msgs.iter()
                            .any(|m| m.role == lilia_harness::AgentRole::User)
                    })
            {
                let active_id = task_id.to_owned();
                self.spawn_turn_worker_with_prepare(
                    window_id,
                    cx,
                    &ctx,
                    active_id,
                    "正在恢复上次中断的回复...",
                    |exec, tid| {
                        let prepared = exec.prepare_regenerate_session(tid, None)?;
                        Ok((prepared.session_id.clone(), prepared))
                    },
                    |exec, _tid, prepared| exec.run_prepared_turn(&prepared),
                )?;
                let _ = self.harness_read().clear_interrupted_task(&parsed_task);
                return Ok(());
            }
        }
        self.show_toast(store, "info", "已定位到中断的会话，可继续或重新生成");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_task_sort_mode(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let current = self.persistence.layout_prefs().task_sort_mode.as_str();
        let next = if current == "title" {
            String::from("recent")
        } else {
            String::from("title")
        };
        self.persistence.update_layout_prefs(
            |prefs| prefs.task_sort_mode = next.clone(),
            false,
            false,
        );
        store.shell().task_sort_mode().set(next);
        self.persist_workspace_layout_prefs(window_id);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn abort_subagent(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        subagent_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        if current_task.is_empty() {
            return Ok(());
        }
        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let aborted = self
            .harness_read()
            .abort_subagent(&parsed_task, subagent_id)?;
        let msg = if aborted {
            format!("已中止子代理：{subagent_id}")
        } else {
            format!("子代理 `{subagent_id}` 当前未在运行")
        };
        self.sync_store_from_harness(
            store,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_task),
            Some(msg.clone()),
        )?;
        self.show_toast(store, "info", msg);
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn toggle_subagent_transcript(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        subagent_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store
            .tools()
            .subagents()
            .expanded_subagent_id()
            .get_untracked()
            == subagent_id
        {
            store
                .tools()
                .subagents()
                .expanded_subagent_id()
                .set(String::new());
            store
                .tools()
                .subagents()
                .active_subagent_transcript()
                .set(Vec::new());
            cx.flush_reactive()?;
            return Ok(());
        }
        let entries = self.harness_read().subagent_transcript(subagent_id)?;
        let rows: Vec<crate::store::SubagentTranscriptRow> = entries
            .into_iter()
            .enumerate()
            .map(|(idx, entry)| crate::store::SubagentTranscriptRow {
                id: format!("{subagent_id}:{idx}"),
                role: entry.role,
                content: entry.content,
            })
            .collect();
        store
            .tools()
            .subagents()
            .expanded_subagent_id()
            .set(subagent_id.to_owned());
        store
            .tools()
            .subagents()
            .active_subagent_transcript()
            .set(rows);
        cx.flush_reactive()?;
        Ok(())
    }
}

pub(super) fn open_project_folder_blocking(
    harness: &lilia_harness::LiliaHarnessRuntime,
    trimmed: &str,
) -> Result<String, String> {
    let dir_path = Path::new(trimmed);
    if !dir_path.is_dir() {
        return Err(format!("项目目录不存在或不可访问: {trimmed}"));
    }
    let canonical_target = WorkspaceSandbox::new(dir_path)
        .map(|s| s.root().to_path_buf())
        .ok();
    let projects = harness.list_projects().map_err(|err| err.to_string())?;
    let existing = projects.into_iter().find(|project| {
        let Some(existing_path) = project.workspace_path.as_deref() else {
            return false;
        };
        if existing_path == trimmed {
            return true;
        }
        let existing_canon = WorkspaceSandbox::new(Path::new(existing_path))
            .map(|s| s.root().to_path_buf())
            .ok();
        match (&canonical_target, existing_canon) {
            (Some(a), Some(b)) => a == &b,
            _ => false,
        }
    });

    if let Some(found) = existing {
        return Ok(found.id.as_str().to_owned());
    }
    let folder_name = dir_path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("Workspace");
    let created = harness
        .create_project(folder_name, Some(trimmed))
        .map_err(|err| err.to_string())?;
    Ok(created.id.as_str().to_owned())
}
