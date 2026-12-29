use super::*;

use lilia_contracts::ProductError;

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
        store.shell().renaming_conversation_id().set(String::new());
        store
            .shell()
            .renaming_project_id()
            .set(project_id.to_owned());
        store.shell().rename_draft().set(current_name);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn start_rename_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_title = store
            .shell()
            .conversations()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == conversation_id)
            .map(|t| t.title)
            .unwrap_or_default();
        store.shell().renaming_project_id().set(String::new());
        store
            .shell()
            .renaming_conversation_id()
            .set(conversation_id.to_owned());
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
        store.shell().renaming_conversation_id().set(String::new());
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
        let conversation_id = store.shell().renaming_conversation_id().get_untracked();
        let draft = store.shell().rename_draft().get_untracked();
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            return self.cancel_rename(window_id, cx);
        }

        if !project_id.is_empty() {
            let pid = ProjectId::new(&project_id).map_err(HarnessError::from)?;
            let _ = self.harness_read().rename_project(&pid, trimmed)?;
        } else if !conversation_id.is_empty() {
            let tid = ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
            let _ = self.harness_read().rename_conversation(&tid, trimmed)?;
        }
        store.shell().renaming_project_id().set(String::new());
        store.shell().renaming_conversation_id().set(String::new());
        store.shell().rename_draft().set(String::new());

        let active_project = store.shell().active_project_id().get_untracked();
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        self.sync_store_from_harness(
            window_id,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            (!active_conversation.is_empty()).then_some(active_conversation.as_str()),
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
        if lilia_harness::is_default_workspace_project_id(project_id) {
            self.show_toast(store, "warning", "默认工作区不可删除");
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        let pid = ProjectId::new(project_id).map_err(HarnessError::from)?;
        self.harness_read().delete_project(&pid)?;
        self.tasks.cancel(&crate::app::tasks::TaskScope::Project(
            project_id.to_owned(),
        ));
        self.drop_open_files_of(project_id);
        self.tell_other_windows(window_id, || ShellMsg::RefreshProjectCommands.into());

        let active_project = store.shell().active_project_id().get_untracked();
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let preferred_project = if active_project != project_id && !active_project.is_empty() {
            active_project.as_str()
        } else {
            lilia_harness::DEFAULT_WORKSPACE_PROJECT_ID
        };
        self.sync_store_from_harness(
            window_id,
            Some(preferred_project),
            (!active_conversation.is_empty()).then_some(active_conversation.as_str()),
            Some(format!("已删除项目 `{project_id}`")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        self.tasks_moved(window_id, cx)?;
        self.show_toast(store, "info", "已删除项目");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn delete_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        self.delete_conversation_noting(window_id, cx, conversation_id, None)
    }

    /// `lost` is said along with the deletion.
    pub(in crate::app) fn delete_conversation_noting(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        lost: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let tid = ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        let _ = self.harness_read().interrupt_conversation(&tid);
        self.harness_read().delete_conversation(&tid)?;
        self.persistence.remove_conversation_draft(conversation_id);
        self.composer.pre_edit_drafts.remove(conversation_id);
        self.composer.submitted_drafts.remove(conversation_id);
        self.composer.sent_from_queue.remove(conversation_id);
        self.composer.waiting_for_directory.remove(conversation_id);
        self.persistence
            .queued_prompts_mut()
            .remove(conversation_id);
        self.persistence
            .set_review_comments(conversation_id, Vec::new());
        let mut pinned = store.shell().pinned_conversation_ids().get_untracked();
        if pinned.iter().any(|id| id == conversation_id) {
            pinned.retain(|id| id != conversation_id);
            store.shell().pinned_conversation_ids().set(pinned.clone());
        }
        let mut archived = store.shell().archived_conversation_ids().get_untracked();
        if archived.iter().any(|id| id == conversation_id) {
            archived.retain(|id| id != conversation_id);
            store.shell().archived_conversation_ids().set(archived);
        }

        let mut gen_ids = store
            .conversation()
            .live()
            .generating_conversation_ids()
            .get_untracked();
        if gen_ids.iter().any(|id| id == conversation_id) {
            gen_ids.retain(|id| id != conversation_id);
            store
                .conversation()
                .live()
                .generating_conversation_ids()
                .set(gen_ids);
        }
        let mut streams = store.conversation().live().live_streams().get_untracked();
        if streams.remove(conversation_id).is_some() {
            store.conversation().live().live_streams().set(streams);
        }
        let mut unread = store
            .conversation()
            .live()
            .unread_conversation_ids()
            .get_untracked();
        if unread.iter().any(|id| id == conversation_id) {
            unread.retain(|id| id != conversation_id);
            store
                .conversation()
                .live()
                .unread_conversation_ids()
                .set(unread);
        }
        let active_project = store.shell().active_project_id().get_untracked();
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let preferred_conversation = (active_conversation != conversation_id
            && !active_conversation.is_empty())
        .then_some(active_conversation.as_str());
        self.sync_store_from_harness(
            window_id,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            preferred_conversation,
            Some(format!("已删除会话 `{conversation_id}`")),
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        self.show_done(store, "info", "已删除会话", lost);
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        self.directory_may_be_free(window_id, cx)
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
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.spawn_load_conversation_selection(
                dispatch_ctx,
                SelectionLoad {
                    project_id: Some(project_id.to_owned()),
                    conversation_id: None,
                    current_conversation_id: Some(current_conversation),
                },
            );
            return Ok(());
        }
        let guard = self.harness_read();
        let projects = guard.list_projects()?;
        let conversations = guard.list_conversations()?;
        drop(guard);
        let next_conversation = super::select_default_active_conversation_id(
            &projects,
            &conversations,
            Some(project_id),
            Some(current_conversation.as_str()),
        );
        self.sync_store_from_harness(
            window_id,
            Some(project_id),
            next_conversation.as_deref(),
            Some(String::from("已切换项目")),
        )?;
        self.refresh_global_pending_interactions(window_id, None);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn select_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let is_gone = ConversationId::new(conversation_id).is_ok_and(|id| {
            let found = self.harness_read().product_store().get_conversation(&id);
            matches!(found, Err(ProductError::NotFound { .. }))
        });
        if is_gone {
            let awaited = store.conversation().timeline().awaited_message();
            awaited.set(None);
            store.outputs().awaited().set(None);
            self.show_toast(store, "error", "会话已不存在");
            cx.flush_reactive()?;
            return Ok(());
        }
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.spawn_load_conversation_selection(
                dispatch_ctx,
                SelectionLoad {
                    project_id: None,
                    conversation_id: Some(conversation_id.to_owned()),
                    current_conversation_id: None,
                },
            );
            return Ok(());
        }
        let conversations = self.harness_read().list_conversations()?;
        let project_id = conversations
            .iter()
            .find(|conversation| conversation.id.as_str() == conversation_id)
            .map(|conversation| conversation.project_id.as_str().to_owned());
        self.sync_store_from_harness(
            window_id,
            project_id.as_deref(),
            Some(conversation_id),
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
        self.open_project_folder_with_new_conversation(window_id, cx, path, None, None)
    }

    pub(super) fn open_project_folder_with_new_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        pending_new_conversation_title: Option<String>,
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
                        pending_new_conversation_title,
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
        let projects = guard.list_projects()?;
        let conversations = guard.list_conversations()?;
        drop(guard);

        if let Some(title) = pending_new_conversation_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.create_launch_conversation_in_project(window_id, cx, &project_id, title)?;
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

        let next_conversation = super::select_default_active_conversation_id(
            &projects,
            &conversations,
            Some(&project_id),
            None,
        );

        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        self.sync_store_from_harness(
            window_id,
            Some(&project_id),
            next_conversation.as_deref(),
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

    pub(super) fn create_launch_conversation_in_project(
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
        let target_project = match self.resolve_existing_project(project_id)? {
            Some(project) if project.archive == ProjectArchiveState::Active => project,
            _ => self.harness_read().ensure_default_workspace_project()?,
        };
        let created = self
            .harness_read()
            .create_conversation(Some(&target_project.id), title)?;
        let _ = self
            .harness_read()
            .ensure_conversation_session(&created.id)?;
        self.apply_project_defaults_to_conversation(&target_project, &created.id);
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let resolved_project_id = target_project.id.as_str().to_owned();
        self.activate_created_conversation(
            window_id,
            cx,
            &resolved_project_id,
            created.id.as_str(),
        )?;
        self.show_toast(store, "success", format!("已创建任务：{title}"));
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        self.focus_composer(window_id, cx);
        Ok(())
    }

    pub fn new_conversation_in_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let inherited_mode = store
            .conversation()
            .session()
            .mode_override()
            .get_untracked()
            .and_then(|key| LiliaMode::ALL.into_iter().find(|mode| mode.as_str() == key));
        let shell = store.shell();
        let is_begun_here = shell.active_conversation_id().get_untracked().is_empty()
            && shell.active_project_id().get_untracked() == project_id;
        let (resolved_project_id, conversation_id) = if is_begun_here {
            self.ensure_active_conversation(window_id, cx)?;
            (
                shell.active_project_id().get_untracked(),
                shell.active_conversation_id().get_untracked(),
            )
        } else {
            self.create_bound_conversation(project_id)?
        };
        if let Some(mode) = inherited_mode {
            self.switch_session_mode(&conversation_id, mode)?;
        }
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        if !store.shell().activity_focus_id().get_untracked().is_empty() {
            store.shell().activity_focus_id().set(String::new());
        }
        self.activate_created_conversation(window_id, cx, &resolved_project_id, &conversation_id)?;
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        self.focus_composer(window_id, cx);
        Ok(())
    }

    pub fn toggle_pin_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_conversation =
            ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        let mut pinned = store.shell().pinned_conversation_ids().get_untracked();
        let now_pinned = !pinned.iter().any(|id| id == conversation_id);
        self.harness_read()
            .product_store()
            .set_conversation_pinned(&parsed_conversation, now_pinned)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        if now_pinned {
            pinned.push(conversation_id.to_owned());
        } else {
            pinned.retain(|id| id != conversation_id);
        }
        store.shell().pinned_conversation_ids().set(pinned);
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

    pub(in crate::app) fn is_conversation_running(
        &self,
        store: Store<WorkbenchStore>,
        conversation_id: &str,
    ) -> bool {
        !conversation_id.is_empty()
            && (self
                .windows
                .values()
                .any(|session| Self::is_conversation_generating(session.store, conversation_id))
                || store
                    .shell()
                    .conversations()
                    .get_untracked()
                    .iter()
                    .any(|t| {
                        t.id == conversation_id
                            && t.run_state == lilia_harness::ConversationRunState::Running
                    }))
    }

    fn persist_archive_conversations(
        &mut self,
        store: Store<WorkbenchStore>,
        conversation_ids: &[String],
    ) -> Result<Vec<ArchivedConversationUndoItem>, DesktopError> {
        let mut archived = store.shell().archived_conversation_ids().get_untracked();
        let mut pinned = store.shell().pinned_conversation_ids().get_untracked();
        let to_archive: Vec<String> = conversation_ids
            .iter()
            .filter(|conversation_id| !archived.iter().any(|id| id == *conversation_id))
            .cloned()
            .collect();
        if to_archive.is_empty() {
            return Ok(Vec::new());
        }
        let mut undo_items = Vec::with_capacity(to_archive.len());
        let guard = self.harness_read();
        let product_store = guard.product_store();
        for conversation_id in &to_archive {
            let parsed_conversation =
                ConversationId::new(conversation_id).map_err(HarnessError::from)?;
            let _ = guard.interrupt_conversation(&parsed_conversation);
            let was_pinned = pinned.iter().any(|id| id == conversation_id);
            product_store
                .set_conversation_archived(&parsed_conversation, true)
                .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
            let _ = product_store.set_conversation_pinned(&parsed_conversation, false);
            archived.push(conversation_id.clone());
            pinned.retain(|id| id != conversation_id);
            undo_items.push(ArchivedConversationUndoItem {
                conversation_id: conversation_id.clone(),
                was_pinned,
            });
        }
        drop(guard);

        store.shell().archived_conversation_ids().set(archived);
        store.shell().pinned_conversation_ids().set(pinned);
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let mut gen_ids = store
            .conversation()
            .live()
            .generating_conversation_ids()
            .get_untracked();
        let gen_before = gen_ids.len();
        gen_ids.retain(|id| !to_archive.iter().any(|archived_id| archived_id == id));
        if gen_ids.len() != gen_before {
            store
                .conversation()
                .live()
                .generating_conversation_ids()
                .set(gen_ids);
            self.sync_tray_running_count();
        }
        let mut streams = store.conversation().live().live_streams().get_untracked();
        let streams_before = streams.len();
        for conversation_id in &to_archive {
            streams.remove(conversation_id);
        }
        if streams.len() != streams_before {
            store.conversation().live().live_streams().set(streams);
        }
        let mut unread = store
            .conversation()
            .live()
            .unread_conversation_ids()
            .get_untracked();
        let unread_before = unread.len();
        unread.retain(|id| !to_archive.iter().any(|archived_id| archived_id == id));
        if unread.len() != unread_before {
            store
                .conversation()
                .live()
                .unread_conversation_ids()
                .set(unread);
        }
        let mut interrupted = store.shell().interrupted_conversations().get_untracked();
        let interrupted_before = interrupted.len();
        interrupted.retain(|row| {
            !to_archive
                .iter()
                .any(|archived_id| archived_id == &row.conversation_id)
        });
        if interrupted.len() != interrupted_before {
            store.shell().interrupted_conversations().set(interrupted);
        }
        let mut queues_changed = false;
        for conversation_id in &to_archive {
            if self
                .persistence
                .queued_prompts_mut()
                .remove(conversation_id)
                .is_some()
            {
                queues_changed = true;
            }
            self.composer.pre_edit_drafts.remove(conversation_id);
            if conversation_id == &active_conversation {
                store
                    .conversation()
                    .composer()
                    .editing_user_turn_index()
                    .set(None);
                self.sync_active_queued_prompts_to_store(store, conversation_id);
            }
        }
        if queues_changed {
            self.persist_drafts_sync();
        }
        Ok(undo_items)
    }

    pub fn toggle_archive_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mut archived = store.shell().archived_conversation_ids().get_untracked();
        let now_archived = !archived.iter().any(|id| id == conversation_id);
        if now_archived {
            if self.is_conversation_running(store, conversation_id) {
                return self.request_confirm(
                    window_id,
                    cx,
                    PendingConfirmAction::ArchiveRunningConversation(conversation_id.to_owned()),
                );
            }
            if self.worktree_needs_check(conversation_id) {
                return self.handle_workplace_message(
                    window_id,
                    cx,
                    None,
                    WorkplaceMsg::EndWorktree {
                        conversation_id: conversation_id.to_owned(),
                        end: WorktreeEnd::Archive,
                    },
                );
            }
            return self.archive_conversation_immediately(window_id, cx, conversation_id);
        }

        let parsed_conversation =
            ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        self.harness_read()
            .product_store()
            .set_conversation_archived(&parsed_conversation, false)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        archived.retain(|id| id != conversation_id);
        store.shell().archived_conversation_ids().set(archived);
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "info", "已取消归档");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn archive_conversation_immediately(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let undo_items =
            self.persist_archive_conversations(store, &[conversation_id.to_owned()])?;
        if undo_items.is_empty() {
            return Ok(());
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast_with_action(
            store,
            "info",
            "已归档会话",
            Some(PendingToastAction::UndoArchiveConversations(undo_items)),
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        self.directory_may_be_free(window_id, cx)
    }

    pub fn undo_archive_conversations(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        toast_id: StableNodeId,
        items: Vec<ArchivedConversationUndoItem>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if !session
            .active_toasts
            .iter()
            .any(|item| item.stable_id() == toast_id)
        {
            return Ok(());
        }
        let store = session.store;
        self.dismiss_toast_node(window_id, cx, toast_id)?;

        let mut archived = store.shell().archived_conversation_ids().get_untracked();
        let mut pinned = store.shell().pinned_conversation_ids().get_untracked();
        let mut restored_count = 0usize;
        let guard = self.harness_read();
        let product_store = guard.product_store();
        for item in &items {
            if let Ok(parsed_conversation) = ConversationId::new(&item.conversation_id)
                && product_store.get_conversation(&parsed_conversation).is_ok()
            {
                product_store
                    .set_conversation_archived(&parsed_conversation, false)
                    .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
                if item.was_pinned {
                    let _ = product_store.set_conversation_pinned(&parsed_conversation, true);
                    if !pinned.iter().any(|id| id == &item.conversation_id) {
                        pinned.push(item.conversation_id.clone());
                    }
                }
                archived.retain(|id| id != &item.conversation_id);
                restored_count += 1;
            }
        }
        drop(guard);

        store.shell().archived_conversation_ids().set(archived);
        store.shell().pinned_conversation_ids().set(pinned);
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_breadcrumb(window_id, cx)?;
        if restored_count > 0 {
            let msg = if restored_count == 1 {
                String::from("已撤销归档")
            } else {
                format!("已撤销归档 {} 条对话", restored_count)
            };
            self.show_toast(store, "info", msg);
            self.sync_window_toast(window_id, cx)?;
        }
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
        if lilia_harness::is_default_workspace_project_id(project_id) {
            self.show_toast(store, "warning", "默认工作区不可归档");
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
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
        self.refresh_global_pending_interactions(window_id, None);
        self.sync_breadcrumb(window_id, cx)?;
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

    /// Tells whether the conversation moved. One that belongs to a task stays, and the user is
    /// told why.
    fn try_move_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
        conversation: &ConversationId,
        project: &ProjectId,
    ) -> Result<bool, DesktopError> {
        let moved = self.harness_read().move_conversation(conversation, project);
        let Err(error) = moved else {
            return Ok(true);
        };
        let linked = {
            let harness = self.harness_read();
            let conversation = harness.product_store().get_conversation(conversation);
            conversation.map_err(HarnessError::from)?.task_id.is_some()
        };
        match error {
            HarnessError::Storage(ProductError::InvalidState { message }) if linked => {
                self.show_toast(store, "warning", message);
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                Ok(false)
            }
            error => Err(error.into()),
        }
    }

    pub fn move_conversation_to_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        target_project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_conversation =
            ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        let parsed_pid = ProjectId::new(target_project_id.trim()).map_err(HarnessError::from)?;
        if !self.try_move_conversation(window_id, cx, store, &parsed_conversation, &parsed_pid)? {
            return Ok(());
        }
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let next_pref_proj = if active_conversation == conversation_id {
            Some(parsed_pid.as_str().to_owned())
        } else {
            let cur = store.shell().active_project_id().get_untracked();
            (!cur.is_empty()).then_some(cur)
        };
        self.sync_store_from_harness(
            window_id,
            next_pref_proj.as_deref(),
            (!active_conversation.is_empty()).then_some(active_conversation.as_str()),
            None,
        )?;
        self.show_toast(store, "success", "已将会话移动到目标项目");
        self.sync_breadcrumb(window_id, cx)?;
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        self.directory_may_be_free(window_id, cx)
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
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &active_conversation) {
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
        if self
            .conversation_read_only_reason(store, &active_conversation)
            .is_some()
        {
            let active_project = store.shell().active_project_id().get_untracked();
            let (resolved_project_id, new_conversation_id) =
                self.create_bound_conversation(&active_project)?;
            self.activate_created_conversation(
                window_id,
                cx,
                &resolved_project_id,
                &new_conversation_id,
            )?;
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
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

    pub(super) fn resume_interrupted_conversation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        if self.guard_conversation_writable(window_id, cx, conversation_id)? {
            return Ok(());
        }
        self.select_conversation(window_id, cx, conversation_id)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_tab().get_untracked().is_full_page() {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        let mut remaining = store.shell().interrupted_conversations().get_untracked();
        remaining.retain(|t| t.conversation_id != conversation_id);
        store.shell().interrupted_conversations().set(remaining);
        if let Some(ctx) = self.dispatch_context_for(window_id, context) {
            let has_provider = self.harness_read().has_registered_provider();
            if has_provider
                && let Ok(parsed_conversation) = ConversationId::new(conversation_id)
                && self
                    .harness_read()
                    .conversation_messages(&parsed_conversation)
                    .is_ok_and(|msgs| {
                        msgs.iter()
                            .any(|m| m.role == lilia_harness::AgentRole::User)
                    })
            {
                let active_id = conversation_id.to_owned();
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
                    |exec, _tid, prepared| exec.run_prepared_turn(prepared),
                )?;
                return Ok(());
            }
        }
        self.show_toast(store, "info", "已定位到中断的会话，可继续或重新生成");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_conversation_sort_mode(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let current = self
            .persistence
            .layout_prefs()
            .conversation_sort_mode
            .as_str();
        let next = if current == "title" {
            String::from("recent")
        } else {
            String::from("title")
        };
        self.persistence.update_layout_prefs(
            |prefs| prefs.conversation_sort_mode = next.clone(),
            false,
            false,
        );
        store.shell().conversation_sort_mode().set(next);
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
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        if current_conversation.is_empty() {
            return Ok(());
        }
        let parsed_conversation =
            ConversationId::new(&current_conversation).map_err(HarnessError::from)?;
        let aborted = self
            .harness_read()
            .abort_subagent(&parsed_conversation, subagent_id)?;
        let msg = if aborted {
            "已中止子代理"
        } else {
            "子代理当前未在运行"
        };
        self.sync_store_from_harness(
            window_id,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_conversation),
            Some(msg.to_owned()),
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
        let subagents = store.tools().subagents();
        subagents.expanded_subagent_id().set(subagent_id.to_owned());
        self.refresh_subagent_transcript(store);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn continue_subagent(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        subagent_id: String,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|window| window.store) else {
            return Ok(());
        };
        let Some(context) = self.dispatch_context_for(window_id, context) else {
            return Ok(());
        };
        let shown = store.shell().active_conversation_id().get_untracked();
        let conversation = ConversationId::new(&shown).map_err(HarnessError::from)?;
        let subagents = store.tools().subagents();
        subagents.continuing_subagent_id().set(String::new());
        let starting = subagents.starting_subagent_ids();
        if starting.get_untracked().contains(&subagent_id) {
            return Ok(());
        }
        starting.update(|starting| starting.push(subagent_id.clone()));
        cx.flush_reactive()?;
        let executor = self.harness_read().turn_executor();
        let watch = self.watch_of_continued_subagent(context.clone(), conversation.clone());
        // Its worktree may have to be made again.
        std::thread::spawn(move || {
            let result = executor.continue_subagent(&conversation, &subagent_id);
            let is_at_work = result.is_ok();
            context.dispatch(
                CodingMsg::SubagentContinued {
                    conversation_id: shown,
                    subagent_id,
                    result: match result {
                        // The user did that and needs no word about it.
                        Err(error) if error.is_cancelled() => Ok(()),
                        result => result.map_err(|error| error.user_message()),
                    },
                }
                .into(),
            );
            drop(executor);
            if is_at_work {
                watch();
            }
        });
        Ok(())
    }

    pub(in crate::app) fn subagent_continued(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        subagent_id: &str,
        result: Result<(), String>,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.windows.get(&window_id).map(|window| window.store) else {
            return Ok(());
        };
        let starting = store.tools().subagents().starting_subagent_ids();
        starting.update(|starting| starting.retain(|id| id != subagent_id));
        if let Err(reason) = result {
            self.show_toast(store, "warning", reason);
        }
        if store.shell().active_conversation_id().get_untracked() == conversation_id {
            self.sync_subagents_and_domain(store, conversation_id)?;
        }
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)
    }

    pub fn open_sidebar_context_menu(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        kind: crate::store::SidebarMenuKind,
        target_id: &str,
        anchor: Option<(f32, f32)>,
    ) -> Result<(), DesktopError> {
        if kind == crate::store::SidebarMenuKind::None || target_id.trim().is_empty() {
            return self.close_sidebar_context_menu(window_id, cx);
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let shell_store = store.shell();
        if shell_store.confirm_open().get_untracked()
            || shell_store.workspace_settings_open().get_untracked()
        {
            return Ok(());
        }
        let exists = match kind {
            crate::store::SidebarMenuKind::None => false,
            crate::store::SidebarMenuKind::Project => shell_store
                .projects()
                .get_untracked()
                .iter()
                .any(|p| p.id == target_id),
            crate::store::SidebarMenuKind::Conversation => shell_store
                .conversations()
                .get_untracked()
                .iter()
                .any(|t| t.id == target_id),
        };
        if !exists {
            return Ok(());
        }
        let resolved_anchor = anchor.unwrap_or_else(|| {
            let trigger_target = match kind {
                crate::store::SidebarMenuKind::Project => {
                    crate::target_ids::project_menu_target_id(target_id)
                }
                crate::store::SidebarMenuKind::Conversation => {
                    crate::target_ids::conversation_menu_target_id(target_id)
                }
                crate::store::SidebarMenuKind::None => String::new(),
            };
            session
                .targets
                .mounted_node_id(cx.world(), &trigger_target)
                .and_then(|node_id| {
                    let world = cx.world();
                    let bounds = world.layout_box(node_id)?;
                    let (mut scroll_x, mut scroll_y) = (0.0f32, 0.0f32);
                    let mut parent = world.parent_id(node_id);
                    while let Some(pid) = parent {
                        if let Some(offset) = world.scroll_offset(pid) {
                            scroll_x += offset.x;
                            scroll_y += offset.y;
                        }
                        parent = world.parent_id(pid);
                    }
                    Some((bounds.x - scroll_x, bounds.bottom() - scroll_y + 4.0))
                })
                .unwrap_or((180.0, 120.0))
        });

        let shell_entity = session.shell;
        let menu_entity = session.sidebar_context_menu;
        let viewport = nana_ui::runtime::LayoutBox {
            x: 0.0,
            y: 0.0,
            width: self.ui.window_size.0.max(320.0),
            height: self.ui.window_size.1.max(240.0),
        };

        shell_store.sidebar_menu_kind().set(kind);
        shell_store
            .sidebar_menu_target_id()
            .set(target_id.to_owned());
        shell_store.sidebar_menu_subview().set(String::new());
        cx.flush_reactive()?;

        cx.update_component(menu_entity, |menu, _| {
            menu.x = resolved_anchor.0;
            menu.y = resolved_anchor.1;
            menu.open = true;
            menu.place_in(viewport);
        })?;
        if let Some(overlay_id) = cx.read(shell_entity, |s| s.overlay)? {
            let host = Entity::<OverlayHost>::from_stable_id(overlay_id);
            let _ = cx.activate_overlay(host, menu_entity)?;
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn set_sidebar_context_menu_subview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        subview: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        session
            .store
            .shell()
            .sidebar_menu_subview()
            .set(subview.to_owned());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn close_sidebar_context_menu(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let menu_entity = session.sidebar_context_menu;
        let shell_entity = session.shell;
        if let Some(overlay_id) = cx.read(shell_entity, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(menu_entity.stable_id()) {
                let _ = cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id));
            }
        }
        self.mark_sidebar_context_menu_closed(window_id, cx)
    }

    pub fn mark_sidebar_context_menu_closed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let menu_entity = session.sidebar_context_menu;
        let _ = cx.update_component(menu_entity, |menu, _| {
            menu.open = false;
        });
        let shell = session.store.shell();
        if shell.sidebar_menu_kind().get_untracked() != crate::store::SidebarMenuKind::None {
            shell
                .sidebar_menu_kind()
                .set(crate::store::SidebarMenuKind::None);
        }
        if !shell.sidebar_menu_target_id().get_untracked().is_empty() {
            shell.sidebar_menu_target_id().set(String::new());
        }
        if !shell.sidebar_menu_subview().get_untracked().is_empty() {
            shell.sidebar_menu_subview().set(String::new());
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_workspace_settings(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let _ = self.close_sidebar_context_menu(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let shell_entity = session.shell;
        let dialog = session.workspace_settings_dialog;
        let parsed_pid = ProjectId::new(project_id).map_err(HarnessError::from)?;
        let project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let shell = store.shell();
        shell
            .workspace_settings_project_id()
            .set(project.id.as_str().to_owned());
        shell.workspace_settings_name().set(project.name);
        shell
            .workspace_settings_path()
            .set(project.workspace_path.unwrap_or_default());
        shell.workspace_settings_permission_mode().set(
            project
                .settings
                .values
                .get("default_permission_mode")
                .cloned()
                .unwrap_or_default(),
        );
        shell.workspace_settings_reasoning_effort().set(
            project
                .settings
                .values
                .get("default_reasoning_effort")
                .cloned()
                .unwrap_or_default(),
        );
        shell.workspace_settings_plan_mode().set(
            project
                .settings
                .values
                .get("default_plan_mode")
                .is_some_and(|v| v == "true"),
        );
        shell.workspace_settings_open().set(true);
        cx.flush_reactive()?;
        if let Some(overlay_id) = cx.read(shell_entity, |s| s.overlay)? {
            let _ = cx.activate_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id), dialog);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn close_workspace_settings(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let dialog_id = session.workspace_settings_dialog.stable_id();
        if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(dialog_id) {
                let _ = cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id));
            }
        }
        if let Some(session) = self.windows.get(&window_id)
            && session
                .store
                .shell()
                .workspace_settings_open()
                .get_untracked()
        {
            session.store.shell().workspace_settings_open().set(false);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn save_workspace_settings(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let shell = store.shell();
        let project_id = shell.workspace_settings_project_id().get_untracked();
        if project_id.trim().is_empty() {
            return self.close_workspace_settings(window_id, cx);
        }
        let name = shell.workspace_settings_name().get_untracked();
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            self.show_toast(store, "warning", "工作区名称不能为空");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let permission_mode = shell.workspace_settings_permission_mode().get_untracked();
        let reasoning_effort = shell.workspace_settings_reasoning_effort().get_untracked();
        let plan_mode = shell.workspace_settings_plan_mode().get_untracked();

        let parsed_pid = ProjectId::new(&project_id).map_err(HarnessError::from)?;
        let mut project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        project.name = trimmed_name.to_owned();
        if permission_mode.trim().is_empty() {
            project.settings.values.remove("default_permission_mode");
        } else {
            project.settings.values.insert(
                String::from("default_permission_mode"),
                permission_mode.trim().to_owned(),
            );
        }
        if reasoning_effort.trim().is_empty() {
            project.settings.values.remove("default_reasoning_effort");
        } else {
            project.settings.values.insert(
                String::from("default_reasoning_effort"),
                reasoning_effort.trim().to_owned(),
            );
        }
        if plan_mode {
            project
                .settings
                .values
                .insert(String::from("default_plan_mode"), String::from("true"));
        } else {
            project.settings.values.remove("default_plan_mode");
        }
        project.revision = project.revision.next();
        self.harness_read()
            .product_store()
            .upsert_project(&project)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;

        self.close_workspace_settings(window_id, cx)?;
        let active_project = store.shell().active_project_id().get_untracked();
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        self.sync_store_from_harness(
            window_id,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            (!active_conversation.is_empty()).then_some(active_conversation.as_str()),
            None,
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(store, "success", "已保存工作区设置");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn open_project_directory(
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
        let project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let Some(raw_path) = project
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            self.show_toast(store, "warning", "该工作区未绑定本地目录");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        };
        let dir = Path::new(raw_path);
        if lilia_harness::is_default_workspace_project_id(project_id) && !dir.exists() {
            let _ = std::fs::create_dir_all(dir);
        }
        if !dir.exists() {
            self.show_toast(store, "warning", format!("工作区目录不存在：{raw_path}"));
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if let Err(err) = crate::app::coding::reveal_path_in_system_file_manager(dir) {
            self.show_toast(store, "error", err);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn copy_project_path(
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
        let project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let Some(raw_path) = project
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            self.show_toast(store, "warning", "该工作区未绑定本地目录");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        };
        match crate::clipboard::write_text(raw_path) {
            Ok(()) => self.show_toast(store, "info", "已复制工作区路径"),
            Err(err) => self.show_toast(store, "danger", format!("复制工作区路径失败: {err:?}")),
        }
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn archive_all_project_conversations(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let archived = store.shell().archived_conversation_ids().get_untracked();
        let target_ids: Vec<String> = store
            .shell()
            .conversations()
            .get_untracked()
            .into_iter()
            .filter(|t| t.project_id == project_id && !t.of_workflow_run)
            .filter(|t| !archived.iter().any(|aid| aid == &t.id))
            .map(|t| t.id)
            .collect();
        let undo_items = self.persist_archive_conversations(store, &target_ids)?;
        if undo_items.is_empty() {
            self.show_toast(store, "info", "当前工作区没有可归档的对话");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }

        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if target_ids.iter().any(|id| id == &active_conversation) {
            let guard = self.harness_read();
            let projects = guard.list_projects()?;
            let conversations = guard.list_conversations()?;
            drop(guard);
            let next_conversation = super::select_default_active_conversation_id(
                &projects,
                &conversations,
                Some(project_id),
                None,
            );
            self.sync_store_from_harness(
                window_id,
                Some(project_id),
                next_conversation.as_deref(),
                None,
            )?;
            self.sync_breadcrumb(window_id, cx)?;
            self.persist_workspace_layout_prefs(window_id);
        }
        self.refresh_global_pending_interactions(window_id, None);
        self.show_toast_with_action(
            store,
            "info",
            match target_ids
                .iter()
                .filter(|id| self.worktree_needs_check(id))
                .count()
            {
                0 => format!("已归档 {} 条对话", undo_items.len()),
                kept => format!(
                    "已归档 {} 条对话，其中 {kept} 条的工作树仍保留",
                    undo_items.len()
                ),
            },
            Some(PendingToastAction::UndoArchiveConversations(undo_items)),
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        self.directory_may_be_free(window_id, cx)
    }

    pub fn copy_conversation_id(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        match crate::clipboard::write_text(conversation_id) {
            Ok(()) => self.show_toast(store, "info", "已复制会话 ID"),
            Err(err) => self.show_toast(store, "danger", format!("复制会话 ID 失败: {err:?}")),
        }
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn continue_conversation_in_project(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        target_project_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let parsed_conversation =
            ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        let parsed_pid = ProjectId::new(target_project_id.trim()).map_err(HarnessError::from)?;
        let target_project = self
            .harness_read()
            .product_store()
            .get_project(&parsed_pid)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        if !self.try_move_conversation(window_id, cx, store, &parsed_conversation, &parsed_pid)? {
            return Ok(());
        }
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        self.sync_store_from_harness(
            window_id,
            Some(parsed_pid.as_str()),
            Some(parsed_conversation.as_str()),
            None,
        )?;
        let context_opt = self.dispatch_context_for(window_id, None);
        let _ = self.sync_workspace_tree_for_project(window_id, context_opt.as_ref(), true);
        self.persist_workspace_layout_prefs(window_id);
        self.sync_breadcrumb(window_id, cx)?;
        self.show_toast(
            store,
            "success",
            format!("已切换到「{}」继续对话", target_project.name),
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        self.focus_composer(window_id, cx);
        self.directory_may_be_free(window_id, cx)
    }

    pub fn open_conversation_in_new_window(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<Vec<WindowCommand>, DesktopError> {
        let parsed_conversation =
            ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        if let Some(&existing_id) = self.dedicated_conversation_windows.get(conversation_id)
            && self.windows.contains_key(&existing_id)
        {
            return Ok(vec![WindowCommand::Focus(existing_id)]);
        }
        let conversation = self
            .harness_read()
            .product_store()
            .get_conversation(&parsed_conversation)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))?;
        let new_id = WindowId(self.next_window_seq.fetch_add(1, Ordering::Relaxed));
        self.pending_window_initial_selection.insert(
            new_id,
            (
                conversation.project_id.as_str().to_owned(),
                conversation.id.as_str().to_owned(),
            ),
        );
        self.dedicated_conversation_windows
            .insert(conversation.id.as_str().to_owned(), new_id);
        let title = if conversation.title.trim().is_empty() {
            String::from("LiliaCode")
        } else {
            format!("{} — LiliaCode", conversation.title.trim())
        };
        let descriptor = nana_ui::WindowDescriptor::new(title).initial_size(
            f64::from(crate::app::DEFAULT_WINDOW_WIDTH),
            f64::from(crate::app::DEFAULT_WINDOW_HEIGHT),
        );
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            self.show_toast(store, "info", "已在独立窗口打开会话");
            let _ = self.sync_window_toast(window_id, cx);
            let _ = cx.flush_reactive();
        }
        Ok(vec![WindowCommand::Open {
            id: new_id,
            settings: descriptor,
        }])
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
