use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lilia_harness::{
    AgentEvent, AskUserAnswer, HarnessError, InteractionRequest, LiveTerminalChunk,
    ModelStreamEvent, PermissionDecision, PermissionDecisionKind, SessionStreamHandle, TaskId,
    TerminalStreamKind, approve_plan_resolution, build_ask_user_resolution,
    cancel_interaction_resolution, parse_ask_user_form, parse_plan_submission,
    reject_plan_with_feedback_resolution,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::AppContext;
use nana_ui::runtime::view::StorePath;
use nana_ui_platform::WindowId;

use crate::composer::{
    attachments_to_content_parts, expand_workspace_mentions, format_prompt_with_attachments,
};
use crate::messages::{ConversationMsg, DesktopMessage, TerminalBrowserMsg};
use crate::store::{
    AskUserCardRow, AskUserOptionRow, AskUserQuestionRow, ConversationStoreStoreFields,
    PlanReviewCardRow, PlanStepRow, SettingsStoreStoreFields, ShellStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStoreStoreFields,
};

use super::{ApprovalResolution, DesktopError, LiliaDesktopApp};

impl LiliaDesktopApp {
    pub(super) fn handle_conversation_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: ConversationMsg,
    ) -> Result<(), DesktopError> {
        match message {
            ConversationMsg::PickComposerAttachments => {
                if let Some(dispatch_ctx) = context.cloned() {
                    std::thread::spawn(move || {
                        let picked = lilia_platform::dialog::pick(lilia_platform::FileDialogRequest {
                            title: Some(String::from("选择文件或图片附件")),
                            multiple: true,
                            ..Default::default()
                        });
                        if !picked.is_empty() {
                            dispatch_ctx.dispatch(ConversationMsg::AttachComposerFiles(picked).into());
                        }
                    });
                }
                Ok(())
            }
            ConversationMsg::AttachComposerFiles(paths) => {
                self.attach_composer_files_with_ctx(window_id, cx, context, paths)
                    .map(|_| ())
            }
            ConversationMsg::PasteClipboardAttachments => self
                .paste_clipboard_attachments_with_ctx(window_id, cx, context)
                .map(|_| ()),
            ConversationMsg::AttachmentsPrepared { rows, toast } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if !rows.is_empty() {
                        let mut attachments =
                            store.conversation().composer_attachments().get_untracked();
                        attachments.extend(rows);
                        store.conversation().composer_attachments().set(attachments);
                    }
                    if let Some((tone, msg)) = toast {
                        self.show_toast(store, tone, msg);
                    }
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(())
            }
            ConversationMsg::RemoveComposerAttachment(id) => {
                self.remove_composer_attachment(window_id, cx, &id)
            }
            ConversationMsg::SelectMentionFile(rel_path) => {
                self.select_mention_file(window_id, cx, &rel_path)
            }
            ConversationMsg::ExecuteSlashCommand(cmd) => self
                .execute_slash_command(window_id, cx, context, &cmd)
                .map(|_| ()),
            ConversationMsg::SubmitPrompt => match context {
                Some(ctx) => self.start_async_submit_prompt(window_id, cx, ctx, None, true),
                None => self.submit_prompt(window_id, cx),
            },
            ConversationMsg::StreamReasoningDelta { task_id, delta } => {
                self.handle_stream_reasoning_delta(window_id, cx, &task_id, &delta)
            }
            ConversationMsg::StreamTextDelta { task_id, delta } => {
                self.handle_stream_text_delta(window_id, cx, &task_id, &delta)
            }
            ConversationMsg::StreamStatusNote { task_id, note } => {
                self.handle_stream_status_note(window_id, cx, &task_id, &note)
            }
            ConversationMsg::TurnFinished {
                task_id,
                status_note,
                error,
                cancelled,
            } => self.handle_turn_finished(window_id, cx, &task_id, status_note, error, cancelled),
            ConversationMsg::StopGeneration => self.stop_generation(window_id, cx),
            ConversationMsg::TogglePlanMode => self.toggle_plan_mode(window_id, cx),
            ConversationMsg::CompactActiveSession => self.compact_active_session(window_id, cx),
            ConversationMsg::ForkActiveSession => self.fork_task_at_turn(window_id, cx, None),
            ConversationMsg::TimelineToggleExpand(row_id) => {
                self.timeline_toggle_expand(window_id, cx, &row_id)
            }
            ConversationMsg::TimelineInspect(row_id) => {
                self.timeline_inspect(window_id, cx, &row_id)
            }
            ConversationMsg::TimelineQuote(row_id) => self.timeline_quote(window_id, cx, &row_id),
            ConversationMsg::TimelineCopy(row_id) => self.timeline_copy(window_id, cx, &row_id),
            ConversationMsg::TimelineRetry(row_id) => {
                let prompt = self
                    .windows
                    .get(&window_id)
                    .and_then(|session| {
                        session
                            .store
                            .conversation()
                            .timeline_entries()
                            .get_untracked()
                            .into_iter()
                            .find(|item| item.id == row_id && item.can_retry)
                    })
                    .map(|entry| entry.copy_text());
                match (prompt, context) {
                    (Some(text), Some(ctx)) => {
                        self.start_async_submit_prompt(window_id, cx, ctx, Some(text), false)
                    }
                    _ => Ok(()),
                }
            }
            ConversationMsg::TimelineRegenerate(row_id) => match context {
                Some(ctx) => self.start_async_regenerate(window_id, cx, ctx, &row_id),
                None => Ok(()),
            },
            ConversationMsg::TimelineFork(row_id) => self.timeline_fork(window_id, cx, &row_id),
            ConversationMsg::TimelineStartEdit(row_id) => {
                self.timeline_start_edit(window_id, cx, &row_id)
            }
            ConversationMsg::CancelEditUserMessage => self.cancel_edit_user_message(window_id, cx),
            ConversationMsg::ToggleAskUserOption {
                interaction_id,
                question_id,
                value,
                multi_select,
            } => self.toggle_ask_user_option(
                window_id,
                cx,
                &interaction_id,
                &question_id,
                &value,
                multi_select,
            ),
            ConversationMsg::SetAskUserFreeText { key, value } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let mut map = session
                        .store
                        .conversation()
                        .ask_user_free_texts()
                        .get_untracked();
                    map.insert(key, value);
                    session.store.conversation().ask_user_free_texts().set(map);
                }
                Ok(())
            }
            ConversationMsg::SetPlanRevisionFeedback {
                interaction_id,
                value,
            } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let mut map = session
                        .store
                        .conversation()
                        .plan_revision_feedbacks()
                        .get_untracked();
                    map.insert(interaction_id, value);
                    session
                        .store
                        .conversation()
                        .plan_revision_feedbacks()
                        .set(map);
                }
                Ok(())
            }
            ConversationMsg::SubmitAskUser { interaction_id } => match context {
                Some(ctx) => self.start_async_submit_ask_user(window_id, cx, ctx, &interaction_id),
                None => Ok(()),
            },
            ConversationMsg::ApprovePlan { interaction_id } => match context {
                Some(ctx) => self.start_async_approve_plan(window_id, cx, ctx, &interaction_id),
                None => Ok(()),
            },
            ConversationMsg::RevisePlan { interaction_id } => match context {
                Some(ctx) => self.start_async_revise_plan(window_id, cx, ctx, &interaction_id),
                None => Ok(()),
            },
            ConversationMsg::CancelInteraction { interaction_id } => match context {
                Some(ctx) => {
                    self.start_async_cancel_interaction(window_id, cx, ctx, &interaction_id)
                }
                None => Ok(()),
            },
            ConversationMsg::ResolveApproval {
                session_id,
                turn_id,
                action_id,
                version,
                approved,
            } => {
                let resolution = ApprovalResolution {
                    session_id,
                    turn_id,
                    action_id,
                    version,
                    approved,
                };
                match context {
                    Some(ctx) => self.start_async_approval(window_id, cx, ctx, resolution),
                    None => self.resolve_approval(window_id, cx, resolution),
                }
            }
            ConversationMsg::UseSkillInComposer(name) => {
                self.use_skill_in_composer(window_id, cx, &name)
            }
            ConversationMsg::SkillPromptLoaded { skill_name, prompt } => {
                let Some(session) = self.windows.get(&window_id) else {
                    return Ok(());
                };
                if let Some(ctx) = context {
                    self.start_async_submit_prompt(window_id, cx, ctx, Some(prompt), false)?;
                } else {
                    let store = session.store;
                    store.conversation().draft_prompt().set(prompt);
                    self.show_toast(store, "info", format!("已载入技能 `{skill_name}`"));
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(())
            }
        }
    }

    pub fn submit_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let prompt = store.conversation().draft_prompt().get_untracked();
        if prompt.trim().is_empty() {
            self.show_toast(store, "warning", "请先输入任务指令后再发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }

        if !self.harness_read().has_registered_provider() {
            store.settings().provider_ready().set(false);
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "尚未配置模型服务，请先在设置中添加模型服务",
            ))));
        }

        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        let (project_id, task_id) = if current_task.is_empty() {
            let (pid, tid, _) = self.create_bound_task(&current_project)?;
            (pid, tid)
        } else {
            (current_project, current_task)
        };

        let workspace_root = self.active_workspace_root(store)?;
        let expanded_prompt = expand_workspace_mentions(&prompt, workspace_root.as_deref());
        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let _result = self
            .harness_read()
            .run_task_prompt(&parsed_task, &expanded_prompt)?;
        store.conversation().draft_prompt().set(String::new());
        self.sync_store_from_harness(
            store,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&task_id),
            None,
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_plan_mode(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        let (project_id, task_id) = if current_task.is_empty() {
            let (pid, tid, _) = self.create_bound_task(&current_project)?;
            (pid, tid)
        } else {
            (current_project, current_task)
        };
        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let next = !self.harness_read().is_task_plan_mode(&parsed_task);
        self.harness_read().set_task_plan_mode(&parsed_task, next)?;
        store.conversation().plan_mode_enabled().set(next);
        let msg = if next {
            "已开启计划模式（只读规划，批准后执行）"
        } else {
            "已关闭计划模式"
        };
        self.sync_store_from_harness(
            store,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&task_id),
            None,
        )?;
        self.show_toast(store, "info", msg);
        self.sync_window_toast(window_id, cx)?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn fork_task_at_turn(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        at_user_turn_index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_task = store.shell().active_task_id().get_untracked();
        if current_task.is_empty() {
            self.show_toast(store, "warning", "当前没有可分叉的会话");
            cx.flush_reactive()?;
            return Ok(());
        }
        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let forked = self
            .harness_read()
            .fork_task(&parsed_task, at_user_turn_index)?;
        let project_id = forked
            .project_id
            .as_ref()
            .map(|id| id.as_str().to_owned())
            .unwrap_or_else(|| store.shell().active_project_id().get_untracked());
        let msg = format!("已分叉新会话：{}", forked.title);
        self.sync_store_from_harness(
            store,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(forked.id.as_str()),
            None,
        )?;
        self.show_toast(store, "success", msg);
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn timeline_fork(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let at_turn = self.windows.get(&window_id).and_then(|session| {
            session
                .store
                .conversation().timeline_entries()
                .get_untracked()
                .into_iter()
                .find(|entry| entry.id == row_id)
                .and_then(|entry| entry.user_turn_index)
        });
        self.fork_task_at_turn(window_id, cx, at_turn)
    }

    pub fn compact_active_session(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        if current_task.is_empty() {
            self.show_toast(store, "warning", "当前没有可压缩的会话");
            cx.flush_reactive()?;
            return Ok(());
        }
        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let report = self.harness_read().compact_task_session(&parsed_task)?;
        let msg = if report.compacted {
            format!(
                "已压缩上下文：合并 {} 轮历史，保留最近 {} 轮",
                report.summarized_turns, report.preserved_turns
            )
        } else {
            String::from("当前会话上下文较短，暂无需压缩")
        };
        self.sync_store_from_harness(
            store,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_task),
            None,
        )?;
        self.show_toast(store, "info", msg);
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn toggle_ask_user_option(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        interaction_id: &str,
        question_id: &str,
        value: &str,
        multi_select: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let prefix = format!("{interaction_id}::{question_id}::");
        let key = format!("{prefix}{value}");
        let mut selected = store.conversation().ask_user_selected().get_untracked();
        if multi_select {
            if let Some(pos) = selected.iter().position(|item| item == &key) {
                selected.remove(pos);
            } else {
                selected.push(key);
            }
        } else {
            selected.retain(|item| !item.starts_with(&prefix));
            selected.push(key);
        }
        store.conversation().ask_user_selected().set(selected);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn timeline_start_edit(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let Some(entry) = store
            .conversation().timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };
        let Some(turn_idx) = entry.user_turn_index else {
            return Ok(());
        };
        store.conversation().editing_user_turn_index().set(Some(turn_idx));
        store.conversation().draft_prompt().set(entry.markdown);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn cancel_edit_user_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.conversation().editing_user_turn_index().set(None);
        store.conversation().draft_prompt().set(String::new());
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn stop_generation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !store.conversation().is_generating().get_untracked() {
            return Ok(());
        }
        let task_id = store.conversation().generating_task_id().get_untracked();
        if !task_id.is_empty()
            && let Ok(parsed) = TaskId::new(&task_id)
        {
            let _ = self.harness_read().interrupt_task(&parsed);
        }
        store
            .conversation().streaming_status_label()
            .set(String::from("正在停止..."));
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn resolve_approval(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        resolution: ApprovalResolution,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        if current_task.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "当前没有选中用于审批的任务",
            ))));
        }

        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let kind = if resolution.approved {
            PermissionDecisionKind::Approved
        } else {
            PermissionDecisionKind::Rejected
        };
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id.clone(),
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        let result = self.harness_read().submit_task_approval(
            &parsed_task,
            &resolution.turn_id,
            vec![decision],
        )?;
        let _ = match result.status {
            lilia_harness::AgentRunStatus::WaitingApproval => "等待工具审批",
            lilia_harness::AgentRunStatus::WaitingInteraction => "等待用户交互",
            lilia_harness::AgentRunStatus::Cancelled => "已停止生成",
            lilia_harness::AgentRunStatus::Failed => "执行失败",
            lilia_harness::AgentRunStatus::BudgetExceeded => "已达到预算上限",
            lilia_harness::AgentRunStatus::Completed => "已处理",
        };
        self.sync_store_from_harness(
            store,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_task),
            None,
        )?;
        cx.flush_reactive()?;
        Ok(())
    }

    fn spawn_turn_worker<F>(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        task_id: String,
        initial_status: &str,
        run_fn: F,
    ) -> Result<(), DesktopError>
    where
        F: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &TaskId,
            ) -> Result<lilia_harness::AgentRunResult, HarnessError>
            + Send
            + 'static,
    {
        self.spawn_turn_worker_with_prepare(
            window_id,
            cx,
            context,
            task_id,
            initial_status,
            |exec, tid| {
                let session = exec.ensure_task_session(tid)?;
                Ok((session.session_id, ()))
            },
            move |exec, tid, ()| run_fn(exec, tid),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_turn_worker_with_prepare<T, P, R>(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        task_id: String,
        initial_status: &str,
        prepare_fn: P,
        run_fn: R,
    ) -> Result<(), DesktopError>
    where
        T: Send + 'static,
        P: FnOnce(&lilia_harness::LiliaTurnExecutor, &TaskId) -> Result<(String, T), HarnessError>
            + Send
            + 'static,
        R: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &TaskId,
                T,
            ) -> Result<lilia_harness::AgentRunResult, HarnessError>
            + Send
            + 'static,
    {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().is_generating().get_untracked() {
            return Ok(());
        }

        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        store.conversation().is_generating().set(true);
        store.conversation().generating_task_id().set(task_id.clone());
        store.conversation().streaming_reply_text().set(String::new());
        store.conversation().streaming_reasoning_text().set(String::new());
        store
            .conversation().streaming_status_label()
            .set(initial_status.to_owned());
        store.tools().live_terminal_stdout().set(String::new());
        store.tools().live_terminal_stderr().set(String::new());
        store.tools().live_terminal_elapsed_ms().set(0);
        cx.flush_reactive()?;
        self.publish_desktop_remote_event(
            "turn.started",
            &task_id,
            serde_json::json!({
                "taskId": task_id,
                "status": "running",
            }),
        );
        self.publish_desktop_remote_event(
            "task.updated",
            &task_id,
            serde_json::json!({
                "taskId": task_id,
                "status": "running",
            }),
        );

        let turn_executor = self.harness_read().turn_executor();
        let dispatch_ctx = context.clone();
        std::thread::spawn(move || {
            let _turn_keep_awake = lilia_platform::power::KeepAwakeGuard::acquire().ok();
            let prepared = match prepare_fn(&turn_executor, &parsed_task) {
                Ok(pair) => pair,
                Err(err) => {
                    let cancelled = err.is_cancelled();
                    dispatch_ctx.dispatch(
                        ConversationMsg::TurnFinished {
                            task_id,
                            status_note: cancelled.then(|| String::from("已停止生成")),
                            error: (!cancelled).then(|| err.to_string()),
                            cancelled,
                        }
                        .into(),
                    );
                    return;
                }
            };
            let (target_session_id, prepared_payload) = prepared;

            let stop_flag = Arc::new(AtomicBool::new(false));
            let term_sub = turn_executor.subscribe_terminal_stream();
            let mut forwarder_handles = Vec::new();
            if let Ok(stream) = turn_executor.subscribe_session_stream(&target_session_id) {
                let SessionStreamHandle { durable, live } = stream;
                let live_stop = Arc::clone(&stop_flag);
                let live_ctx = dispatch_ctx.clone();
                let live_task_id = task_id.clone();
                forwarder_handles.push(std::thread::spawn(move || {
                    let forward_live = |ev: lilia_harness::LiveModelStreamEvent| match ev.event {
                        ModelStreamEvent::ReasoningDelta { text, .. } if !text.is_empty() => {
                            live_ctx.dispatch(
                                ConversationMsg::StreamReasoningDelta {
                                    task_id: live_task_id.clone(),
                                    delta: text,
                                }
                                .into(),
                            );
                        }
                        ModelStreamEvent::MessageDelta { text, .. } if !text.is_empty() => {
                            live_ctx.dispatch(
                                ConversationMsg::StreamTextDelta {
                                    task_id: live_task_id.clone(),
                                    delta: text,
                                }
                                .into(),
                            );
                        }
                        _ => {}
                    };
                    while !live_stop.load(Ordering::Acquire) {
                        if let Some(ev) = live.recv_timeout(Duration::from_secs(1)) {
                            forward_live(ev);
                            while let Some(more) = live.try_recv() {
                                forward_live(more);
                            }
                        }
                    }
                    while let Some(more) = live.try_recv() {
                        forward_live(more);
                    }
                }));

                let durable_stop = Arc::clone(&stop_flag);
                let durable_ctx = dispatch_ctx.clone();
                let durable_task_id = task_id.clone();
                forwarder_handles.push(std::thread::spawn(move || {
                    let forward_durable = |envelopes: Vec<lilia_harness::AgentEventEnvelope>| {
                        for env in envelopes {
                            match env.event {
                                AgentEvent::ToolCallStarted { name, .. } => {
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamStatusNote {
                                            task_id: durable_task_id.clone(),
                                            note: format!("正在执行 {name}..."),
                                        }
                                        .into(),
                                    );
                                }
                                AgentEvent::ToolCallCompleted { .. } => {
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamStatusNote {
                                            task_id: durable_task_id.clone(),
                                            note: String::from("正在整理回复..."),
                                        }
                                        .into(),
                                    );
                                }
                                _ => {}
                            }
                        }
                    };
                    while !durable_stop.load(Ordering::Acquire) {
                        match durable.next_timeout(Duration::from_secs(1)) {
                            Ok(Some(envelopes)) => {
                                forward_durable(envelopes);
                                while let Ok(Some(more)) = durable.next_timeout(Duration::ZERO) {
                                    forward_durable(more);
                                }
                            }
                            Ok(None) => {}
                            Err(_) => break,
                        }
                    }
                    while let Ok(Some(more)) = durable.next_timeout(Duration::ZERO) {
                        forward_durable(more);
                    }
                }));
            }

            let term_stop = Arc::clone(&stop_flag);
            let term_ctx = dispatch_ctx.clone();
            let term_session_id = target_session_id.clone();
            forwarder_handles.push(std::thread::spawn(move || {
                let forward_terminal = |chunk: LiveTerminalChunk| {
                    if chunk
                        .session_id
                        .as_deref()
                        .is_some_and(|sid| sid != term_session_id)
                    {
                        return;
                    }
                    if chunk.text.is_empty() {
                        return;
                    }
                    term_ctx.dispatch(
                        TerminalBrowserMsg::LiveTerminalChunkReceived {
                            call_id: chunk.call_id.unwrap_or_default(),
                            is_stderr: matches!(chunk.stream, TerminalStreamKind::Stderr),
                            text: chunk.text,
                            elapsed_ms: chunk.elapsed_ms,
                        }
                        .into(),
                    );
                };
                while !term_stop.load(Ordering::Acquire) {
                    if let Some(chunk) = term_sub.recv_timeout(Duration::from_secs(1)) {
                        forward_terminal(chunk);
                        while let Some(more) = term_sub.try_recv() {
                            forward_terminal(more);
                        }
                    }
                }
                while let Some(more) = term_sub.try_recv() {
                    forward_terminal(more);
                }
            }));

            let outcome = run_fn(&turn_executor, &parsed_task, prepared_payload);
            stop_flag.store(true, Ordering::Release);
            let _ = forwarder_handles;

            let finished: DesktopMessage = match outcome {
                Ok(run) => ConversationMsg::TurnFinished {
                    task_id,
                    status_note: Some(
                        match run.status {
                            lilia_harness::AgentRunStatus::WaitingApproval => "等待工具审批",
                            lilia_harness::AgentRunStatus::WaitingInteraction => "等待用户交互",
                            lilia_harness::AgentRunStatus::Cancelled => "已停止生成",
                            lilia_harness::AgentRunStatus::Failed => "执行失败",
                            lilia_harness::AgentRunStatus::BudgetExceeded => "已达到预算上限",
                            lilia_harness::AgentRunStatus::Completed => "本轮回复已完成",
                        }
                        .to_owned(),
                    ),
                    error: None,
                    cancelled: matches!(run.status, lilia_harness::AgentRunStatus::Cancelled),
                }
                .into(),
                Err(err) if err.is_cancelled() => ConversationMsg::TurnFinished {
                    task_id,
                    status_note: Some(String::from("已停止生成")),
                    error: None,
                    cancelled: true,
                }
                .into(),
                Err(err) => ConversationMsg::TurnFinished {
                    task_id,
                    status_note: None,
                    error: Some(err.to_string()),
                    cancelled: false,
                }
                .into(),
            };
            dispatch_ctx.dispatch(finished);
        });

        Ok(())
    }

    pub(super) fn start_async_submit_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        override_prompt: Option<String>,
        clear_draft: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().is_generating().get_untracked() {
            let msg = "当前有任务正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let raw_prompt = override_prompt
            .clone()
            .unwrap_or_else(|| store.conversation().draft_prompt().get_untracked());
        let attachments = if clear_draft {
            store.conversation().composer_attachments().get_untracked()
        } else {
            Vec::new()
        };

        let trimmed_raw = raw_prompt.trim().to_owned();

        if clear_draft
            && attachments.is_empty()
            && !store.shell().active_tab().get_untracked().is_full_page()
            && self.execute_slash_command(window_id, cx, Some(context), &trimmed_raw)?
        {
            return Ok(());
        }

        let workspace_root = self.active_workspace_root(store)?;
        if trimmed_raw.is_empty() && attachments.is_empty() {
            self.show_toast(store, "warning", "请先输入任务指令后再发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if !store.settings().provider_ready().get_untracked() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "尚未配置模型服务，请先在设置中添加模型服务",
            ))));
        }

        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        let (project_id, task_id) = if current_task.is_empty() {
            let (pid, tid, _) = self.create_bound_task(&current_project)?;
            (pid, tid)
        } else {
            (current_project, current_task)
        };

        let editing_turn = if override_prompt.is_some() {
            store.conversation().editing_user_turn_index().set(None);
            None
        } else {
            store.conversation().editing_user_turn_index().get_untracked()
        };
        if clear_draft {
            store.conversation().draft_prompt().set(String::new());
            store.conversation().composer_attachments().set(Vec::new());
            store.conversation().editing_user_turn_index().set(None);
        }

        let title_seed = if trimmed_raw.is_empty() {
            attachments
                .first()
                .map(|a| a.filename.clone())
                .unwrap_or_else(|| String::from("附件任务"))
        } else {
            trimmed_raw.clone()
        };
        if editing_turn.is_none()
            && let Ok(parsed_task) = TaskId::new(&task_id)
        {
            let _ = self
                .harness_read()
                .auto_title_task_if_default(&parsed_task, &title_seed);
        }
        self.sync_active_task_projection(
            store,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&task_id),
        )?;
        self.sync_breadcrumb(window_id, cx)?;

        let parts = attachments_to_content_parts(&attachments);
        if let Some(user_turn_index) = editing_turn {
            self.spawn_turn_worker_with_prepare(
                window_id,
                cx,
                context,
                task_id,
                "正在重新生成...",
                move |exec, tid| {
                    let expanded_raw =
                        expand_workspace_mentions(&trimmed_raw, workspace_root.as_deref());
                    let effective_prompt =
                        format_prompt_with_attachments(&expanded_raw, &attachments);
                    let prepared = exec.prepare_edit_session_with_parts(
                        tid,
                        user_turn_index,
                        &effective_prompt,
                        parts,
                    )?;
                    Ok((prepared.session_id.clone(), prepared))
                },
                |exec, _tid, prepared| exec.run_prepared_turn(&prepared),
            )
        } else {
            self.spawn_turn_worker(
                window_id,
                cx,
                context,
                task_id,
                "正在连接模型...",
                move |exec, tid| {
                    let expanded_raw =
                        expand_workspace_mentions(&trimmed_raw, workspace_root.as_deref());
                    let effective_prompt =
                        format_prompt_with_attachments(&expanded_raw, &attachments);
                    exec.run_task_prompt_with_parts(tid, &effective_prompt, parts)
                },
            )
        }
    }

    pub(super) fn start_async_regenerate(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().is_generating().get_untracked() {
            let msg = "当前有任务正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if !store.settings().provider_ready().get_untracked() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "尚未配置模型服务，请先在设置中添加模型服务",
            ))));
        }
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            return Ok(());
        }
        let entries = store.conversation().timeline_entries().get_untracked();
        let Some(target_entry) = entries.iter().find(|item| item.id == row_id) else {
            return Ok(());
        };
        let Some(target_turn) = target_entry.user_turn_index else {
            return Ok(());
        };
        self.spawn_turn_worker_with_prepare(
            window_id,
            cx,
            context,
            task_id,
            "正在重新生成...",
            move |exec, tid| {
                let prepared = exec.prepare_regenerate_session(tid, Some(target_turn))?;
                Ok((prepared.session_id.clone(), prepared))
            },
            |exec, _tid, prepared| exec.run_prepared_turn(&prepared),
        )
    }

    pub(super) fn start_async_submit_ask_user(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        interaction_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().is_generating().get_untracked() {
            let msg = "当前有任务正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            return Ok(());
        }
        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let pending = self
            .harness_read()
            .task_pending_interactions(&parsed_task)?;
        let Some(req) = pending
            .into_iter()
            .find(|item| item.interaction_id == interaction_id)
        else {
            return Ok(());
        };
        let Some(form) = parse_ask_user_form(&req) else {
            return Ok(());
        };
        let selected_keys = store.conversation().ask_user_selected().get_untracked();
        let free_texts = store.conversation().ask_user_free_texts().get_untracked();
        let answers = build_ask_user_answers(interaction_id, &form, &selected_keys, &free_texts);
        let turn_id = req.turn_id.clone();
        let resolution = build_ask_user_resolution(&req, answers);
        let mut next_free_texts = free_texts;
        let prefix = format!("{interaction_id}::");
        next_free_texts.retain(|k, _| !k.starts_with(&prefix));
        store.conversation().ask_user_free_texts().set(next_free_texts);
        store.conversation().ask_user_selected().set(Vec::new());
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            "正在提交回答并继续执行...",
            move |exec, tid| exec.submit_task_interaction(tid, &turn_id, vec![resolution]),
        )
    }

    pub(super) fn start_async_approve_plan(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        interaction_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().is_generating().get_untracked() {
            let msg = "当前有任务正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            return Ok(());
        }
        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let pending = self
            .harness_read()
            .task_pending_interactions(&parsed_task)?;
        let Some(req) = pending
            .into_iter()
            .find(|item| item.interaction_id == interaction_id)
        else {
            return Ok(());
        };
        let mut feedbacks = store.conversation().plan_revision_feedbacks().get_untracked();
        let note_raw = feedbacks.remove(interaction_id).unwrap_or_default();
        let note = (!note_raw.trim().is_empty()).then(|| note_raw.trim().to_owned());
        let turn_id = req.turn_id.clone();
        let resolution = approve_plan_resolution(&req, note);
        store.conversation().plan_revision_feedbacks().set(feedbacks);
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            "已批准计划，正在执行...",
            move |exec, tid| exec.submit_task_interaction(tid, &turn_id, vec![resolution]),
        )
    }

    pub(super) fn start_async_revise_plan(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        interaction_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().is_generating().get_untracked() {
            let msg = "当前有任务正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let mut feedbacks = store.conversation().plan_revision_feedbacks().get_untracked();
        let feedback = feedbacks.get(interaction_id).cloned().unwrap_or_default();
        let trimmed = feedback.trim().to_owned();
        if trimmed.is_empty() {
            self.show_toast(store, "warning", "请先输入计划修改意见");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            return Ok(());
        }
        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let pending = self
            .harness_read()
            .task_pending_interactions(&parsed_task)?;
        let Some(req) = pending
            .into_iter()
            .find(|item| item.interaction_id == interaction_id)
        else {
            return Ok(());
        };
        let turn_id = req.turn_id.clone();
        let resolution = reject_plan_with_feedback_resolution(&req, trimmed);
        feedbacks.remove(interaction_id);
        store.conversation().plan_revision_feedbacks().set(feedbacks);
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            "正在按修改意见修订计划...",
            move |exec, tid| exec.submit_task_interaction(tid, &turn_id, vec![resolution]),
        )
    }

    pub(super) fn start_async_cancel_interaction(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        interaction_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().is_generating().get_untracked() {
            let msg = "当前有任务正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            return Ok(());
        }
        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let pending = self
            .harness_read()
            .task_pending_interactions(&parsed_task)?;
        let Some(req) = pending
            .into_iter()
            .find(|item| item.interaction_id == interaction_id)
        else {
            return Ok(());
        };
        let turn_id = req.turn_id.clone();
        let resolution = cancel_interaction_resolution(&req, Some(String::from("用户取消了交互")));
        let mut next_free_texts = store.conversation().ask_user_free_texts().get_untracked();
        let prefix = format!("{interaction_id}::");
        next_free_texts.retain(|k, _| !k.starts_with(&prefix));
        store.conversation().ask_user_free_texts().set(next_free_texts);
        store.conversation().ask_user_selected().set(Vec::new());
        let mut feedbacks = store.conversation().plan_revision_feedbacks().get_untracked();
        feedbacks.remove(interaction_id);
        store.conversation().plan_revision_feedbacks().set(feedbacks);
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            "正在取消当前交互...",
            move |exec, tid| exec.submit_task_interaction(tid, &turn_id, vec![resolution]),
        )
    }

    pub(super) fn start_async_approval(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        resolution: ApprovalResolution,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().is_generating().get_untracked() {
            let msg = "当前有任务正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "当前没有选中用于交互确认的任务",
            ))));
        }
        let kind = if resolution.approved {
            PermissionDecisionKind::Approved
        } else {
            PermissionDecisionKind::Rejected
        };
        let turn_id = resolution.turn_id.clone();
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id,
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            "正在继续执行...",
            move |exec, tid| exec.submit_task_approval(tid, &turn_id, vec![decision]),
        )
    }

    fn publish_desktop_remote_event(
        &self,
        event_type: &str,
        task_id: &str,
        payload: serde_json::Value,
    ) {
        let has_bridge = self
            .remote_bridge
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false);
        if has_bridge {
            self.harness_read().remote_manager().publish_event(
                event_type,
                (!task_id.is_empty()).then(|| task_id.to_owned()),
                None,
                payload,
            );
        }
    }

    pub(super) fn handle_stream_reasoning_delta(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        delta: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().generating_task_id().get_untracked() != task_id {
            return Ok(());
        }
        let mut buf = store.conversation().streaming_reasoning_text().get_untracked();
        buf.push_str(delta);
        store.conversation().streaming_reasoning_text().set(buf);
        if store.conversation().streaming_reply_text().get_untracked().is_empty() {
            store
                .conversation().streaming_status_label()
                .set(String::from("正在思考..."));
        }
        self.publish_desktop_remote_event(
            "turn.event",
            task_id,
            serde_json::json!({ "kind": "reasoning.delta", "text": delta }),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn handle_stream_text_delta(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        delta: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().generating_task_id().get_untracked() != task_id {
            return Ok(());
        }
        let mut buf = store.conversation().streaming_reply_text().get_untracked();
        buf.push_str(delta);
        store.conversation().streaming_reply_text().set(buf);
        self.publish_desktop_remote_event(
            "turn.event",
            task_id,
            serde_json::json!({ "kind": "message.delta", "text": delta }),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn handle_stream_status_note(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        note: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.conversation().generating_task_id().get_untracked() != task_id {
            return Ok(());
        }
        store.conversation().streaming_status_label().set(note.to_owned());
        let _ = self.sync_subagents_and_domain(store, task_id);
        self.publish_desktop_remote_event(
            "turn.event",
            task_id,
            serde_json::json!({ "kind": "status", "note": note }),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn handle_turn_finished(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        status_note: Option<String>,
        error: Option<String>,
        cancelled: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store.conversation().is_generating().set(false);
        store.conversation().generating_task_id().set(String::new());
        store.conversation().streaming_reply_text().set(String::new());
        store.conversation().streaming_reasoning_text().set(String::new());
        store.conversation().streaming_status_label().set(String::new());
        store.tools().agent_terminal_running().set(false);
        store.tools().live_terminal_stdout().set(String::new());
        store.tools().live_terminal_stderr().set(String::new());
        store.tools().live_terminal_elapsed_ms().set(0);

        let topic = if cancelled {
            "turn.cancelled"
        } else if error.is_some() {
            "turn.failed"
        } else {
            "turn.completed"
        };
        let status_payload = if cancelled {
            "cancelled"
        } else if error.is_some() {
            "failed"
        } else {
            "completed"
        };
        self.publish_desktop_remote_event(
            topic,
            task_id,
            serde_json::json!({
                "taskId": task_id,
                "status": status_payload,
                "error": error,
            }),
        );
        self.publish_desktop_remote_event(
            "task.updated",
            task_id,
            serde_json::json!({
                "taskId": task_id,
                "status": status_payload,
            }),
        );

        let active_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
        let sync_task = if active_task.is_empty() {
            task_id
        } else {
            active_task.as_str()
        };
        let _ = status_note;
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            self.spawn_load_task_selection(
                dispatch_ctx.clone(),
                (!active_project.is_empty()).then_some(active_project.clone()),
                Some(sync_task.to_owned()),
                None,
            );
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let m10 = crate::app::settings::collect_m10_settings_payload(&guard);
                drop(guard);
                dispatch_ctx.dispatch(
                    crate::messages::SettingsMsg::M10SettingsLoaded(Box::new(m10)).into(),
                );
            });
            self.refresh_workspace_files_with_ctx(window_id, cx, None)?;
            self.refresh_diff_with_ctx(window_id, cx, None)?;
        } else {
            self.sync_store_from_harness(
                store,
                (!active_project.is_empty()).then_some(active_project.as_str()),
                Some(sync_task),
                None,
            )?;
        }
        if cancelled {
            self.show_toast(store, "info", "已停止生成");
        } else if let Some(err_msg) = error {
            self.show_toast(store, "danger", err_msg);
        }
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }
}

pub(crate) fn build_ask_user_answers(
    interaction_id: &str,
    form: &lilia_harness::AskUserForm,
    selected_keys: &[String],
    free_texts: &BTreeMap<String, String>,
) -> Vec<AskUserAnswer> {
    form.questions
        .iter()
        .map(|q| {
            let prefix = format!("{interaction_id}::{}::", q.id);
            let chosen: Vec<String> = selected_keys
                .iter()
                .filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned))
                .collect();
            let free_key = format!("{interaction_id}::{}", q.id);
            let q_free_text = if q.allow_free_text {
                free_texts
                    .get(&free_key)
                    .map(|raw| raw.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            } else {
                None
            };
            AskUserAnswer {
                question_id: q.id.clone(),
                selected_options: chosen,
                free_text: q_free_text,
            }
        })
        .collect()
}

pub(crate) fn interaction_rows_from_requests(
    requests: &[InteractionRequest],
) -> (Vec<AskUserCardRow>, Vec<PlanReviewCardRow>) {
    let mut ask_rows = Vec::new();
    let mut plan_rows = Vec::new();
    for req in requests {
        if let Some(plan) = parse_plan_submission(req) {
            plan_rows.push(PlanReviewCardRow {
                session_id: req.session_id.clone(),
                turn_id: req.turn_id.clone(),
                version: req.version,
                interaction_id: req.interaction_id.clone(),
                title: plan.title,
                summary: plan.summary.unwrap_or_default(),
                plan_markdown: plan.plan,
                steps: plan
                    .steps
                    .into_iter()
                    .map(|step| PlanStepRow {
                        title: step.title,
                        detail: step.detail.unwrap_or_default(),
                    })
                    .collect(),
                risks: plan.risks,
            });
        } else if let Some(form) = parse_ask_user_form(req) {
            ask_rows.push(AskUserCardRow {
                session_id: req.session_id.clone(),
                turn_id: req.turn_id.clone(),
                version: req.version,
                interaction_id: req.interaction_id.clone(),
                prompt: form.prompt.unwrap_or_default(),
                questions: form
                    .questions
                    .into_iter()
                    .map(|q| AskUserQuestionRow {
                        id: q.id,
                        question: q.question,
                        options: q
                            .options
                            .into_iter()
                            .map(|opt| {
                                let value = opt.effective_value().to_owned();
                                AskUserOptionRow {
                                    label: opt.label,
                                    description: opt.description.unwrap_or_default(),
                                    value,
                                }
                            })
                            .collect(),
                        multi_select: q.multi_select,
                        allow_free_text: q.allow_free_text,
                    })
                    .collect(),
            });
        }
    }
    (ask_rows, plan_rows)
}
