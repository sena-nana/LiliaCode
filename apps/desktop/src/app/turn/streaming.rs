use std::collections::{BTreeSet, HashMap};

use nana_ui::runtime::view::Store;

use super::*;
use crate::app::workplace::prepare_directory;
use crate::app::{PendingStreamDelta, STREAM_FLUSH_INTERVAL};
use crate::messages::TurnError;
use crate::store::{SelectionLoad, WorkbenchStore};

impl LiliaDesktopApp {
    pub(super) fn spawn_turn_worker<F>(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        conversation_id: String,
        initial_status: &str,
        run_fn: F,
    ) -> Result<(), DesktopError>
    where
        F: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &ConversationId,
            ) -> Result<lilia_harness::AgentRunResult, HarnessError>
            + Send
            + 'static,
    {
        self.spawn_turn_worker_with_prompt(
            window_id,
            cx,
            context,
            conversation_id,
            initial_status,
            None,
            run_fn,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_turn_worker_with_prompt<F>(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        conversation_id: String,
        initial_status: &str,
        pending_user_prompt: Option<String>,
        run_fn: F,
    ) -> Result<(), DesktopError>
    where
        F: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &ConversationId,
            ) -> Result<lilia_harness::AgentRunResult, HarnessError>
            + Send
            + 'static,
    {
        self.spawn_turn_worker_with_prepare_and_prompt(
            window_id,
            cx,
            context,
            conversation_id,
            initial_status,
            pending_user_prompt,
            |exec, tid| {
                let session = exec.ensure_conversation_session(tid)?;
                Ok((session.session_id, ()))
            },
            move |exec, tid, ()| run_fn(exec, tid),
        )
    }

    /// Shows what went along with the message that was just sent.
    pub(super) fn show_attached_files(
        &self,
        window_id: WindowId,
        conversation_id: &str,
        attached_files: Vec<TimelineAttachedFile>,
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let live = session.store.conversation().live().live_streams();
        let mut streams = live.get_untracked();
        if let Some(stream) = streams.get_mut(conversation_id) {
            stream.pending_attached_files = attached_files;
            live.set(streams);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn spawn_turn_worker_with_prepare<T, P, R>(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        conversation_id: String,
        initial_status: &str,
        prepare_fn: P,
        run_fn: R,
    ) -> Result<(), DesktopError>
    where
        T: Send + 'static,
        P: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &ConversationId,
            ) -> Result<(String, T), HarnessError>
            + Send
            + 'static,
        R: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &ConversationId,
                T,
            ) -> Result<lilia_harness::AgentRunResult, HarnessError>
            + Send
            + 'static,
    {
        self.spawn_turn_worker_with_prepare_and_prompt(
            window_id,
            cx,
            context,
            conversation_id,
            initial_status,
            None,
            prepare_fn,
            run_fn,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn spawn_turn_worker_with_prepare_and_prompt<T, P, R>(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        conversation_id: String,
        initial_status: &str,
        pending_user_prompt: Option<String>,
        prepare_fn: P,
        run_fn: R,
    ) -> Result<(), DesktopError>
    where
        T: Send + 'static,
        P: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &ConversationId,
            ) -> Result<(String, T), HarnessError>
            + Send
            + 'static,
        R: FnOnce(
                &lilia_harness::LiliaTurnExecutor,
                &ConversationId,
                T,
            ) -> Result<lilia_harness::AgentRunResult, HarnessError>
            + Send
            + 'static,
    {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if Self::is_conversation_generating(store, &conversation_id) {
            return Ok(());
        }

        let parsed_conversation =
            ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let mut gen_ids = store
            .conversation()
            .live()
            .generating_conversation_ids()
            .get_untracked();
        if !gen_ids.iter().any(|id| id == &conversation_id) {
            gen_ids.push(conversation_id.clone());
            store
                .conversation()
                .live()
                .generating_conversation_ids()
                .set(gen_ids);
        }
        self.sync_tray_running_count();
        let mut streams = store.conversation().live().live_streams().get_untracked();
        let mut stream_state = LiveConversationStreamState::empty(conversation_id.clone());
        stream_state.status_label = initial_status.to_owned();
        if let Some(prompt) = pending_user_prompt
            && !prompt.trim().is_empty()
        {
            stream_state.set_pending_user_prompt(prompt);
        }
        streams.insert(conversation_id.clone(), stream_state);
        store.conversation().live().live_streams().set(streams);
        store
            .tools()
            .terminal()
            .live_terminal_stdout()
            .set(String::new());
        store
            .tools()
            .terminal()
            .live_terminal_stderr()
            .set(String::new());
        store.tools().terminal().live_terminal_elapsed_ms().set(0);
        cx.flush_reactive()?;
        self.publish_desktop_remote_event(
            "turn.started",
            &conversation_id,
            serde_json::json!({
                "taskId": conversation_id,
                "status": "running",
            }),
        );
        self.publish_desktop_remote_event(
            "task.updated",
            &conversation_id,
            serde_json::json!({
                "taskId": conversation_id,
                "status": "running",
            }),
        );

        let turn_executor = self.harness_read().turn_executor();
        let elicit_harness = self.harness_arc();
        let activity_harness = self.harness_arc();
        let subagent_approvals = Arc::clone(&self.subagent_approvals);
        let process_watches = Arc::clone(&self.process_watches);
        let dispatch_ctx = context.clone();
        let undoing = self.undoing.clone();
        undoing.begin_answer(&conversation_id);
        std::thread::spawn(move || {
            let _turn_keep_awake = lilia_platform::power::KeepAwakeGuard::acquire().ok();
            if !undoing.wait_for(&conversation_id) {
                dispatch_ctx.dispatch(
                    ConversationMsg::TurnFinished {
                        conversation_id,
                        status_note: Some(String::from("已停止生成")),
                        error: None,
                        cancelled: true,
                        completed_cleanly: false,
                    }
                    .into(),
                );
                return;
            }
            let prepared = match prepare_fn(&turn_executor, &parsed_conversation) {
                Ok(pair) => pair,
                Err(err) => {
                    let cancelled = err.is_cancelled();
                    dispatch_ctx.dispatch(
                        ConversationMsg::TurnFinished {
                            conversation_id,
                            status_note: cancelled.then(|| String::from("已停止生成")),
                            error: (!cancelled).then(|| (&err).into()),
                            cancelled,
                            completed_cleanly: false,
                        }
                        .into(),
                    );
                    return;
                }
            };
            let (target_session_id, prepared_payload) = prepared;
            // Answers that this drops do not come back with their files.
            dispatch_ctx.dispatch(ConversationMsg::UndosChanged(conversation_id.clone()).into());

            let stop_flag = Arc::new(AtomicBool::new(false));
            let term_sub = turn_executor.subscribe_terminal_stream();
            let mut forwarder_handles = Vec::new();
            let conversation_stream = turn_executor
                .subscribe_conversation_stream(&parsed_conversation)
                .ok();
            let session_tracker = conversation_stream
                .as_ref()
                .map(|stream| stream.tracker.clone());
            if let Some(stream) = conversation_stream {
                let ConversationStreamHandle {
                    mut durable, live, ..
                } = stream;
                let live_stop = Arc::clone(&stop_flag);
                let live_ctx = dispatch_ctx.clone();
                let live_conversation_id = conversation_id.clone();
                forwarder_handles.push(std::thread::spawn(move || {
                    let forward_live = |ev: lilia_harness::LiveModelStreamEvent| match ev.event {
                        ModelStreamEvent::ReasoningDelta { text, .. } if !text.is_empty() => {
                            live_ctx.dispatch(
                                ConversationMsg::StreamReasoningDelta {
                                    conversation_id: live_conversation_id.clone(),
                                    delta: text,
                                }
                                .into(),
                            );
                        }
                        ModelStreamEvent::MessageDelta { text, .. } if !text.is_empty() => {
                            live_ctx.dispatch(
                                ConversationMsg::StreamTextDelta {
                                    conversation_id: live_conversation_id.clone(),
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
                let durable_conversation_id = conversation_id.clone();
                let mut subagent_live = turn_executor.subscribe_subagent_live();
                let subagent_tracker = session_tracker.clone();
                forwarder_handles.push(std::thread::spawn(move || {
                    let forward_durable = |envelopes: Vec<lilia_harness::AgentEventEnvelope>| {
                        for env in envelopes {
                            match env.event {
                                AgentEvent::ToolCallStarted {
                                    call_id,
                                    name,
                                    input,
                                    ..
                                } => {
                                    let summary = summarize_tool_input(&name, &input);
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamToolCallStarted {
                                            conversation_id: durable_conversation_id.clone(),
                                            call_id,
                                            tool_name: name.clone(),
                                            summary,
                                        }
                                        .into(),
                                    );
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamStatusNote {
                                            conversation_id: durable_conversation_id.clone(),
                                            note: format!("正在执行 {name}..."),
                                        }
                                        .into(),
                                    );
                                }
                                AgentEvent::ToolCallCompleted {
                                    call_id, summary, ..
                                } => {
                                    let ok = !is_tool_summary_explicit_failure(&summary);
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamToolCallFinished {
                                            conversation_id: durable_conversation_id.clone(),
                                            call_id,
                                            ok,
                                            detail: summary,
                                        }
                                        .into(),
                                    );
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamStatusNote {
                                            conversation_id: durable_conversation_id.clone(),
                                            note: String::from("正在整理回复..."),
                                        }
                                        .into(),
                                    );
                                }
                                AgentEvent::ToolResult {
                                    call_id, summary, ..
                                } => {
                                    let ok = !is_tool_summary_explicit_failure(&summary);
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamToolCallFinished {
                                            conversation_id: durable_conversation_id.clone(),
                                            call_id,
                                            ok,
                                            detail: summary,
                                        }
                                        .into(),
                                    );
                                }
                                AgentEvent::SubAgentStatus { status, .. } => {
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamStatusNote {
                                            conversation_id: durable_conversation_id.clone(),
                                            note: status.summary,
                                        }
                                        .into(),
                                    );
                                }
                                _ => {}
                            }
                        }
                    };
                    let drain_subagent_live = |rx: &mut lilia_harness::SubagentLiveSubscription| {
                        if let Some(tracker) = subagent_tracker.as_ref() {
                            for note in tracker.drain_status_notes() {
                                durable_ctx.dispatch(
                                    ConversationMsg::StreamStatusNote {
                                        conversation_id: durable_conversation_id.clone(),
                                        note,
                                    }
                                    .into(),
                                );
                            }
                        }
                        while let Some(up) = rx.try_recv() {
                            let matches = subagent_tracker
                                .as_ref()
                                .map(|t| t.matches_session(Some(&up.parent_session_id)))
                                .unwrap_or(true);
                            if matches && !up.node.summary.trim().is_empty() {
                                durable_ctx.dispatch(
                                    ConversationMsg::StreamStatusNote {
                                        conversation_id: durable_conversation_id.clone(),
                                        note: up.node.summary,
                                    }
                                    .into(),
                                );
                            }
                        }
                    };
                    while !durable_stop.load(Ordering::Acquire) {
                        drain_subagent_live(&mut subagent_live);
                        match durable.next_timeout(Duration::from_millis(200)) {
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
                    drain_subagent_live(&mut subagent_live);
                    while let Ok(Some(more)) = durable.next_timeout(Duration::ZERO) {
                        forward_durable(more);
                    }
                }));
            }

            let term_stop = Arc::clone(&stop_flag);
            let term_ctx = dispatch_ctx.clone();
            let term_session_id = target_session_id.clone();
            let term_tracker = session_tracker;
            forwarder_handles.push(std::thread::spawn(move || {
                let forward_terminal = |chunk: LiveTerminalChunk| {
                    let matches = term_tracker
                        .as_ref()
                        .map(|t| t.matches_session(chunk.session_id.as_deref()))
                        .unwrap_or_else(|| {
                            !chunk
                                .session_id
                                .as_deref()
                                .is_some_and(|sid| sid != term_session_id)
                        });
                    if !matches {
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

            let activity_stop = Arc::clone(&stop_flag);
            let activity_ctx = dispatch_ctx.clone();
            let activity_conversation = parsed_conversation.clone();
            forwarder_handles.push(std::thread::spawn(move || {
                super::session_activity::watch_session_activity(
                    &activity_harness,
                    &subagent_approvals,
                    &process_watches,
                    &activity_ctx,
                    &activity_conversation,
                    &activity_stop,
                );
            }));

            let elicit_stop = Arc::clone(&stop_flag);
            let elicit_ctx = dispatch_ctx.clone();
            forwarder_handles.push(std::thread::spawn(move || {
                let mut last_elicitations: Vec<crate::store::McpElicitationRow> = Vec::new();
                while !elicit_stop.load(Ordering::Acquire) {
                    if let Ok(guard) = elicit_harness.try_read() {
                        let next = crate::app::settings::collect_mcp_elicitation_rows(&guard);
                        drop(guard);
                        if next != last_elicitations {
                            last_elicitations = next.clone();
                            elicit_ctx.dispatch(SettingsMsg::McpElicitationsSynced(next).into());
                        }
                    }
                    for _ in 0..5 {
                        if elicit_stop.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                if let Ok(guard) = elicit_harness.try_read() {
                    let next = crate::app::settings::collect_mcp_elicitation_rows(&guard);
                    drop(guard);
                    if next != last_elicitations {
                        elicit_ctx.dispatch(SettingsMsg::McpElicitationsSynced(next).into());
                    }
                }
            }));

            let outcome = run_fn(&turn_executor, &parsed_conversation, prepared_payload);
            stop_flag.store(true, Ordering::Release);
            let _ = forwarder_handles;

            let finished: DesktopMessage = match outcome {
                Ok(run) => ConversationMsg::TurnFinished {
                    conversation_id,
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
                    completed_cleanly: matches!(
                        run.status,
                        lilia_harness::AgentRunStatus::Completed
                    ),
                }
                .into(),
                Err(err) if err.is_cancelled() => ConversationMsg::TurnFinished {
                    conversation_id,
                    status_note: Some(String::from("已停止生成")),
                    error: None,
                    cancelled: true,
                    completed_cleanly: false,
                }
                .into(),
                Err(err) => ConversationMsg::TurnFinished {
                    conversation_id,
                    status_note: None,
                    error: Some((&err).into()),
                    cancelled: false,
                    completed_cleanly: false,
                }
                .into(),
            };
            dispatch_ctx.dispatch(finished);
        });

        Ok(())
    }

    pub(in crate::app) fn start_async_submit_prompt(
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
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if self.guard_conversation_writable(window_id, cx, &active_conversation)? {
            return Ok(());
        }
        self.hold_to_shown_permission(store)?;
        let raw_prompt = override_prompt.clone().unwrap_or_else(|| {
            store
                .conversation()
                .composer()
                .draft_prompt()
                .get_untracked()
        });
        let trimmed_raw = raw_prompt.trim().to_owned();
        let is_own_draft =
            clear_draft && !store.shell().active_tab().get_untracked().is_full_page();
        if is_own_draft && self.take_plugin_command(window_id, cx, store, &trimmed_raw)? {
            return Ok(());
        }
        if Self::is_conversation_generating(store, &active_conversation) {
            if override_prompt.is_none() && clear_draft {
                return self.enqueue_active_composer_prompt(window_id, cx);
            }
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if has_blocking_interaction_untracked(store) {
            self.show_toast(store, "warning", "请先处理当前待确认的审批或交互请求");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let attachments = if clear_draft {
            store
                .conversation()
                .composer()
                .composer_attachments()
                .get_untracked()
        } else {
            Vec::new()
        };

        if is_own_draft && attachments.is_empty() {
            if self.execute_slash_command(window_id, cx, Some(context), &trimmed_raw)? {
                return Ok(());
            }
            let skills = store
                .conversation()
                .composer()
                .discovered_skills()
                .get_untracked();
            if let Some(unknown) = unrecognized_slash_command(&trimmed_raw, &skills) {
                self.show_toast(
                    store,
                    "warning",
                    format!("未知命令 /{unknown}，输入 /help 查看可用命令"),
                );
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
        }

        if trimmed_raw.is_empty() && attachments.is_empty() {
            self.show_toast(store, "warning", "请先输入任务指令后再发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let has_provider = store.settings().provider_ready().get_untracked()
            || self.harness_read().has_registered_provider();
        if !has_provider {
            if !store.shell().providers_initialized().get_untracked() {
                self.queue_pending_provider_init_action(
                    crate::app::PendingProviderInitAction::AsyncSubmit {
                        window_id,
                        override_prompt,
                        clear_draft,
                    },
                );
                self.show_toast(store, "info", "模型服务正在初始化，就绪后将自动发送...");
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "尚未配置模型服务，请先在设置中添加模型服务",
            ))));
        }

        let editing_turn = store
            .conversation()
            .composer()
            .editing_user_turn_index()
            .get_untracked()
            .filter(|_| override_prompt.is_none());
        let edit = match editing_turn {
            Some(turn) => {
                let wish = ReplacementWish::ResendEdited;
                let dropped = self.replaceable_answers(
                    window_id,
                    cx,
                    context,
                    &active_conversation,
                    turn,
                    wish,
                )?;
                let Some(dropped) = dropped else {
                    return Ok(());
                };
                Some((turn, dropped))
            }
            None => None,
        };

        if self.hold_for_parallel_work(
            window_id,
            cx,
            store,
            &active_conversation,
            override_prompt.as_deref(),
        ) {
            cx.flush_reactive()?;
            return Ok(());
        }

        let editor = clear_draft
            .then(|| self.capture_editor_context(window_id, cx))
            .flatten();
        let attached_files = attached_files(editor.as_ref());
        let current_project = store.shell().active_project_id().get_untracked();
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        let (project_id, conversation_id) = if current_conversation.is_empty() {
            if !clear_draft {
                // What is in the composer is not what is sent.
                self.ensure_active_conversation(window_id, cx)?;
                let shell = store.shell();
                (
                    shell.active_project_id().get_untracked(),
                    shell.active_conversation_id().get_untracked(),
                )
            } else {
                self.begin_conversation(window_id, &current_project)?
            }
        } else {
            (current_project, current_conversation)
        };

        if override_prompt.is_some() {
            store
                .conversation()
                .composer()
                .editing_user_turn_index()
                .set(None);
            self.composer.pre_edit_drafts.remove(&conversation_id);
        }
        store
            .conversation()
            .overlays()
            .answer_replacement()
            .set(None);

        let title_seed = if trimmed_raw.is_empty() {
            attachments
                .first()
                .map(|a| a.filename.clone())
                .unwrap_or_else(|| String::from("附件任务"))
        } else {
            trimmed_raw.clone()
        };
        if edit.is_none()
            && let Ok(parsed_conversation) = ConversationId::new(&conversation_id)
        {
            let _ = self
                .harness_read()
                .auto_title_conversation_if_default(&parsed_conversation, &title_seed);
        }
        let turn_id = new_turn_id();
        let saved_for_recovery = clear_draft.then(|| SubmittedDraft {
            turn_id: turn_id.clone(),
            was_to_be_recorded: false,
            prompt: raw_prompt.clone(),
            attachments: attachments.clone(),
            editor: editor.clone(),
            skipped_editor_files: forget_skipped_editor_files(store, &active_conversation),
            edited: edit.as_ref().map(|(user_turn_index, _)| EditedMessage {
                user_turn_index: *user_turn_index,
                draft_before: self.composer.pre_edit_drafts.remove(&conversation_id),
            }),
        });
        if clear_draft {
            if !trimmed_raw.is_empty() {
                self.record_prompt_history(&trimmed_raw);
            }
            store
                .conversation()
                .composer()
                .editing_user_turn_index()
                .set(None);
            self.composer.pre_edit_drafts.remove(&conversation_id);
            self.clear_active_draft(window_id, cx);
            self.persistence.remove_conversation_draft(&conversation_id);
            self.persist_drafts_sync();
        }
        self.sync_active_conversation_projection(
            window_id,
            store,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&conversation_id),
        )?;
        self.sync_breadcrumb(window_id, cx)?;

        let parts = attachments_to_content_parts(&attachments);
        let optimistic_prompt = {
            let formatted = format_prompt_with_attachments(&trimmed_raw, &attachments);
            if formatted.trim().is_empty() && !attachments.is_empty() {
                format!("{} 个附件", attachments.len())
            } else {
                formatted
            }
        };
        let notify = context.clone();
        let sent_conversation = conversation_id.clone();
        let spawn_result = if let Some((user_turn_index, dropped)) = edit {
            let mut entries = store
                .conversation()
                .timeline()
                .timeline_entries()
                .get_untracked();
            if let Some(cut_idx) = entries.iter().position(|e| {
                e.role == crate::timeline::TimelineRole::User
                    && e.user_turn_index == Some(user_turn_index)
            }) {
                entries.truncate(cut_idx);
                store
                    .conversation()
                    .timeline()
                    .timeline_entries()
                    .set(entries);
            }
            self.spawn_turn_worker_with_prepare_and_prompt(
                window_id,
                cx,
                context,
                conversation_id,
                "正在重新生成...",
                Some(optimistic_prompt),
                move |exec, tid| {
                    let workspace_root = prepare_directory(exec, tid, &trimmed_raw, &notify)?;
                    let expanded_raw = expand_prompt_mentions_with_mcp(
                        &trimmed_raw,
                        workspace_root.as_deref(),
                        |server, uri| {
                            exec.read_mcp_resource(tid, server, uri)
                                .map(|val| format_mcp_resource_value(&val))
                                .map_err(|e| e.to_string())
                        },
                    );
                    let effective_prompt =
                        format_prompt_with_attachments(&expanded_raw, &attachments);
                    let mut prepared = exec.prepare_edit_dropping(
                        tid,
                        user_turn_index,
                        &effective_prompt,
                        parts,
                        &dropped,
                    )?;
                    prepared.editor = editor;
                    prepared.name_message(turn_id);
                    Ok((prepared.session_id.clone(), prepared))
                },
                |exec, _tid, prepared| exec.run_prepared_turn(prepared),
            )
        } else {
            self.spawn_turn_worker_with_prompt(
                window_id,
                cx,
                context,
                conversation_id,
                "正在连接模型...",
                Some(optimistic_prompt),
                move |exec, tid| {
                    let workspace_root = prepare_directory(exec, tid, &trimmed_raw, &notify)?;
                    let expanded_raw = expand_prompt_mentions_with_mcp(
                        &trimmed_raw,
                        workspace_root.as_deref(),
                        |server, uri| {
                            exec.read_mcp_resource(tid, server, uri)
                                .map(|val| format_mcp_resource_value(&val))
                                .map_err(|e| e.to_string())
                        },
                    );
                    let effective_prompt =
                        format_prompt_with_attachments(&expanded_raw, &attachments);
                    exec.run_conversation_prompt_with_editor(
                        tid,
                        &effective_prompt,
                        parts,
                        editor,
                        turn_id,
                    )
                },
            )
        };
        if spawn_result.is_err() {
            if let Some(draft) = saved_for_recovery {
                self.put_back_submitted_draft(window_id, cx, store, &sent_conversation, draft);
                let _ = cx.flush_reactive();
            }
        } else {
            self.show_attached_files(window_id, &sent_conversation, attached_files);
            if let Some(draft) = saved_for_recovery {
                self.composer
                    .submitted_drafts
                    .insert(sent_conversation, draft);
            }
            store.conversation().workplace().started().set(true);
        }
        spawn_result
    }

    pub(in crate::app) fn start_async_regenerate(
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
        self.hold_to_shown_permission(store)?;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &conversation_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if has_blocking_interaction_untracked(store) {
            self.show_toast(store, "warning", "请先处理当前待确认的审批或交互请求");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let has_provider = store.settings().provider_ready().get_untracked()
            || self.harness_read().has_registered_provider();
        if !has_provider {
            if !store.shell().providers_initialized().get_untracked() {
                self.queue_pending_provider_init_action(
                    crate::app::PendingProviderInitAction::Regenerate {
                        window_id,
                        row_id: row_id.to_owned(),
                    },
                );
                self.show_toast(store, "info", "模型服务正在初始化，就绪后将自动重新生成...");
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "尚未配置模型服务，请先在设置中添加模型服务",
            ))));
        }
        if conversation_id.is_empty() {
            return Ok(());
        }
        let entries = store
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked();
        let Some(target_entry) = entries.iter().find(|item| item.id == row_id) else {
            return Ok(());
        };
        let Some(target_turn) = target_entry.user_turn_index else {
            return Ok(());
        };
        let wish = ReplacementWish::Regenerate {
            row_id: row_id.to_owned(),
        };
        let Some(dropped) =
            self.replaceable_answers(window_id, cx, context, &conversation_id, target_turn, wish)?
        else {
            return Ok(());
        };
        self.spawn_turn_worker_with_prepare(
            window_id,
            cx,
            context,
            conversation_id,
            "正在重新生成...",
            move |exec, tid| {
                let prepared = exec.prepare_regenerate_dropping(tid, target_turn, &dropped)?;
                Ok((prepared.session_id.clone(), prepared))
            },
            |exec, _tid, prepared| exec.run_prepared_turn(prepared),
        )
    }

    pub(super) fn publish_desktop_remote_event(
        &self,
        event_type: &str,
        conversation_id: &str,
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
                (!conversation_id.is_empty()).then(|| conversation_id.to_owned()),
                None,
                payload,
            );
        }
    }

    pub(crate) fn handle_stream_reasoning_delta(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        delta: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !Self::is_conversation_generating(store, conversation_id) {
            return Ok(());
        }
        self.timers
            .pending_stream_deltas
            .entry(conversation_id.to_owned())
            .or_default()
            .push_reasoning(delta);
        self.publish_desktop_remote_event(
            "turn.event",
            conversation_id,
            serde_json::json!({ "kind": "reasoning.delta", "text": delta }),
        );
        self.maybe_flush_stream_deltas(window_id, cx, false)
    }

    pub(crate) fn handle_stream_text_delta(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        delta: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !Self::is_conversation_generating(store, conversation_id) {
            return Ok(());
        }
        self.timers
            .pending_stream_deltas
            .entry(conversation_id.to_owned())
            .or_default()
            .push_reply(delta);
        self.publish_desktop_remote_event(
            "turn.event",
            conversation_id,
            serde_json::json!({ "kind": "message.delta", "text": delta }),
        );
        self.maybe_flush_stream_deltas(window_id, cx, false)
    }

    pub(in crate::app) fn handle_stream_status_note(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        note: &str,
    ) -> Result<(), DesktopError> {
        self.flush_pending_stream_deltas(window_id, cx)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !Self::is_conversation_generating(store, conversation_id) {
            return Ok(());
        }
        let mut streams = store.conversation().live().live_streams().get_untracked();
        let entry = streams
            .entry(conversation_id.to_owned())
            .or_insert_with(|| LiveConversationStreamState::empty(conversation_id.to_owned()));
        entry.status_label = note.to_owned();
        store.conversation().live().live_streams().set(streams);
        if store.shell().active_conversation_id().get_untracked() == conversation_id {
            let _ = self.sync_subagents_and_domain(store, conversation_id);
        }
        self.publish_desktop_remote_event(
            "turn.event",
            conversation_id,
            serde_json::json!({ "kind": "status", "note": note }),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn handle_stream_tool_call_started(
        &mut self,
        window_id: WindowId,
        conversation_id: &str,
        call_id: &str,
        tool_name: &str,
        summary: &str,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.flush_pending_stream_deltas(window_id, cx)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !Self::is_conversation_generating(store, conversation_id) {
            return Ok(());
        }
        let mut streams = store.conversation().live().live_streams().get_untracked();
        let entry = streams
            .entry(conversation_id.to_owned())
            .or_insert_with(|| LiveConversationStreamState::empty(conversation_id.to_owned()));
        entry.push_tool_started(call_id, tool_name, summary);
        store.conversation().live().live_streams().set(streams);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn handle_stream_tool_call_finished(
        &mut self,
        window_id: WindowId,
        conversation_id: &str,
        call_id: &str,
        ok: bool,
        detail: &str,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.flush_pending_stream_deltas(window_id, cx)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mut streams = store.conversation().live().live_streams().get_untracked();
        if let Some(entry) = streams.get_mut(conversation_id) {
            entry.push_tool_finished(call_id, ok, detail);
            store.conversation().live().live_streams().set(streams);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    fn put_back_submitted_draft(
        &mut self,
        window_id: WindowId,
        cx: &AppContext,
        store: Store<WorkbenchStore>,
        conversation_id: &str,
        draft: SubmittedDraft,
    ) {
        // A message that is gone cannot be replaced; the draft then takes its place at the end.
        if let Some(edited) = draft.edited
            && edited.user_turn_index < self.user_turns(conversation_id).len()
        {
            let editing = store.conversation().composer().editing_user_turn_index();
            editing.set(Some(edited.user_turn_index));
            if let Some(before) = edited.draft_before {
                let drafts = &mut self.composer.pre_edit_drafts;
                drafts.insert(conversation_id.to_owned(), before);
            }
        }
        self.set_active_draft_prompt(window_id, cx, draft.prompt);
        self.set_active_draft_attachments(window_id, cx, draft.attachments);
        skip_editor_files(store, conversation_id, draft.skipped_editor_files);
    }

    /// Leaves a message in the conversation that cannot go back to the composer. The turn ends for
    /// the window with `finished`, once that is done or failed.
    fn record_stopped_draft(
        &self,
        context: RuntimeProgramContext<DesktopMessage>,
        conversation: ConversationId,
        draft: &SubmittedDraft,
        finished: ConversationMsg,
    ) {
        let executor = self.harness_read().turn_executor();
        let prompt = format_prompt_with_attachments(draft.prompt.trim(), &draft.attachments);
        let parts = attachments_to_content_parts(&draft.attachments);
        let editor = draft.editor.clone();
        let turn_id = draft.turn_id.clone();
        std::thread::spawn(move || {
            let recorded =
                executor.record_stopped_prompt(&conversation, &prompt, parts, editor, turn_id);
            if let Err(err) = recorded {
                eprintln!("warning: a stopped message was not recorded: {err}");
            }
            context.dispatch(finished.into());
        });
    }

    /// Before the program ends: what was sent but is in no conversation yet is there again after
    /// the next start.
    pub(in crate::app) fn keep_unrecorded_messages(&mut self) {
        for (id, (item, turn_id)) in std::mem::take(&mut self.composer.sent_from_queue) {
            if !self.is_message_recorded(&id, &turn_id) {
                self.keep_queued_prompt(&id, item, 0);
            }
        }
        for (id, draft) in std::mem::take(&mut self.composer.submitted_drafts) {
            if self.is_message_recorded(&id, &draft.turn_id) {
                continue;
            }
            if self.persistence.has_conversation_draft(&id) {
                let item = self.queued_prompt(draft.prompt, draft.attachments, draft.editor);
                self.keep_queued_prompt(&id, item, 0);
            } else {
                let persistence = &mut self.persistence;
                persistence.set_conversation_draft(&id, draft.prompt, draft.attachments);
            }
        }
        self.persist_drafts_sync();
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn handle_turn_finished(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        status_note: Option<String>,
        error: Option<TurnError>,
        cancelled: bool,
        completed_cleanly: bool,
    ) -> Result<(), DesktopError> {
        self.flush_pending_stream_deltas(window_id, cx)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let has_error = error.is_some();
        let active_project = store.shell().active_project_id().get_untracked();
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let is_background_conversation =
            !active_conversation.is_empty() && active_conversation != conversation_id;
        let (had_streamed_reply, had_live_content) = store
            .conversation()
            .live()
            .live_streams()
            .get_untracked()
            .get(conversation_id)
            .map(|s| (!s.reply_text.trim().is_empty(), s.has_live_content()))
            .unwrap_or((false, false));
        let is_refused = error.as_ref().is_some_and(|error| error.is_message_refused);

        if let Some((item, turn_id)) = self.composer.sent_from_queue.remove(conversation_id)
            && !completed_cleanly
        {
            if !self.is_message_recorded(conversation_id, &turn_id) {
                // The message that it was stopped for goes first.
                let steered = &self.composer.steer_queued_conversation_ids;
                let place = usize::from(steered.contains(conversation_id));
                self.put_back_queued_prompt(window_id, conversation_id, item, place);
            } else if is_refused {
                // The queue would send it again by itself.
                let draft = SubmittedDraft {
                    prompt: item.prompt,
                    attachments: item.attachments,
                    editor: item.editor,
                    skipped_editor_files: BTreeSet::new(),
                    edited: None,
                    turn_id,
                    was_to_be_recorded: false,
                };
                let drafts = &mut self.composer.submitted_drafts;
                drafts.insert(conversation_id.to_owned(), draft);
            }
        }
        if let Some(mut draft) = self.composer.submitted_drafts.remove(conversation_id) {
            let is_lost =
                !completed_cleanly && !self.is_message_recorded(conversation_id, &draft.turn_id);
            let composer = store.conversation().composer();
            let has_newer_draft = if is_background_conversation {
                self.persistence.has_conversation_draft(conversation_id)
            } else {
                !composer.draft_prompt().get_untracked().trim().is_empty()
                    || !composer.composer_attachments().get_untracked().is_empty()
            };
            if has_newer_draft {
                if is_lost
                    && cancelled
                    && !draft.was_to_be_recorded
                    && let Some(context) = self.dispatch_context_for(window_id, None)
                    && let Ok(conversation) = ConversationId::new(conversation_id)
                {
                    let finished = ConversationMsg::TurnFinished {
                        conversation_id: conversation_id.to_owned(),
                        status_note,
                        error,
                        cancelled,
                        completed_cleanly,
                    };
                    self.record_stopped_draft(context, conversation, &draft, finished);
                    draft.was_to_be_recorded = true;
                    let drafts = &mut self.composer.submitted_drafts;
                    drafts.insert(conversation_id.to_owned(), draft);
                    return Ok(());
                }
                if is_lost {
                    let item = self.queued_prompt(draft.prompt, draft.attachments, draft.editor);
                    let steered = &self.composer.steer_queued_conversation_ids;
                    let place = usize::from(steered.contains(conversation_id));
                    self.put_back_queued_prompt(window_id, conversation_id, item, place);
                }
            } else if is_lost || (is_refused && !had_streamed_reply) {
                if is_background_conversation {
                    self.persistence.set_conversation_draft(
                        conversation_id,
                        draft.prompt,
                        draft.attachments,
                    );
                    self.persist_drafts_sync();
                    skip_editor_files(store, conversation_id, draft.skipped_editor_files);
                } else {
                    self.put_back_submitted_draft(window_id, cx, store, conversation_id, draft);
                }
            }
        }
        let error = error.map(|error| error.text);

        let mut gen_ids = store
            .conversation()
            .live()
            .generating_conversation_ids()
            .get_untracked();
        gen_ids.retain(|id| id != conversation_id);
        let any_still_generating = !gen_ids.is_empty();
        store
            .conversation()
            .live()
            .generating_conversation_ids()
            .set(gen_ids);
        self.sync_tray_running_count();

        let is_archived_conversation =
            crate::store::conversation_read_only_reason_untracked(store, conversation_id).is_some();
        if is_background_conversation && !cancelled && !is_archived_conversation {
            let mut unread = store
                .conversation()
                .live()
                .unread_conversation_ids()
                .get_untracked();
            if !unread.iter().any(|id| id == conversation_id) {
                unread.push(conversation_id.to_owned());
                store
                    .conversation()
                    .live()
                    .unread_conversation_ids()
                    .set(unread);
            }
        }

        if !is_background_conversation || !any_still_generating {
            store.tools().terminal().agent_terminal_running().set(false);
            store
                .tools()
                .terminal()
                .live_terminal_stdout()
                .set(String::new());
            store
                .tools()
                .terminal()
                .live_terminal_stderr()
                .set(String::new());
            store.tools().terminal().live_terminal_elapsed_ms().set(0);
        }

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
            conversation_id,
            serde_json::json!({
                "taskId": conversation_id,
                "status": status_payload,
                "error": error,
            }),
        );
        self.publish_desktop_remote_event(
            "task.updated",
            conversation_id,
            serde_json::json!({
                "taskId": conversation_id,
                "status": status_payload,
            }),
        );

        let sync_conversation = if active_conversation.is_empty() {
            conversation_id
        } else {
            active_conversation.as_str()
        };
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let mut streams = store.conversation().live().live_streams().get_untracked();
            if !is_background_conversation && had_live_content && error.is_none() {
                if let Some(entry) = streams.get_mut(conversation_id) {
                    entry.handing_off = true;
                    entry.status_label.clear();
                }
            } else {
                streams.remove(conversation_id);
            }
            store.conversation().live().live_streams().set(streams);
            let shown = SelectionLoad {
                project_id: (!active_project.is_empty()).then_some(active_project),
                conversation_id: Some(sync_conversation.to_owned()),
                current_conversation_id: None,
            };
            self.spawn_reload_selection(dispatch_ctx.clone(), store, shown);
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                let m10 = crate::app::settings::collect_m10_settings_payload(&guard);
                let usage_overview = guard
                    .global_usage_stats()
                    .ok()
                    .map(|stats| crate::store::GlobalUsageOverview::from_harness(&stats));
                drop(guard);
                dispatch_ctx.dispatch(
                    crate::messages::SettingsMsg::M10SettingsLoaded(Box::new(m10)).into(),
                );
                if let Some(overview) = usage_overview {
                    dispatch_ctx.dispatch(
                        crate::messages::ConversationMsg::GlobalUsageLoaded(Box::new(overview))
                            .into(),
                    );
                }
            });
            self.refresh_workspace_files_with_ctx(window_id, cx, None)?;
            self.refresh_diff_with_ctx(window_id, cx, None)?;
        } else {
            self.sync_store_from_harness(
                window_id,
                (!active_project.is_empty()).then_some(active_project.as_str()),
                Some(sync_conversation),
                None,
            )?;
            let mut streams = store.conversation().live().live_streams().get_untracked();
            streams.remove(conversation_id);
            store.conversation().live().live_streams().set(streams);
            if let Ok(stats) = self.harness_read().global_usage_stats() {
                let overview = crate::store::GlobalUsageOverview::from_harness(&stats);
                if store.settings().global_usage().get_untracked() != overview {
                    store.settings().global_usage().set(overview);
                }
            }
        }

        let conversation_title = store
            .shell()
            .conversations()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == conversation_id)
            .map(|t| t.title)
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| conversation_id.to_owned());

        if !self.is_in_front() && !cancelled {
            let notification = if let Some(err_msg) = error.as_deref() {
                Some((
                    "LiliaCode · 任务失败",
                    format!("「{conversation_title}」执行失败：{err_msg}"),
                ))
            } else if status_note.as_deref() == Some("等待工具审批") {
                Some((
                    "LiliaCode · 需要工具审批",
                    format!("「{conversation_title}」等待你的审批"),
                ))
            } else if status_note.as_deref() == Some("等待用户交互") {
                Some((
                    "LiliaCode · 等待你的回复",
                    format!("「{conversation_title}」等待你的确认"),
                ))
            } else if completed_cleanly {
                Some((
                    "LiliaCode · 任务已完成",
                    format!("「{conversation_title}」已完成回复"),
                ))
            } else {
                None
            };
            if let Some((title, body)) = notification {
                let _ = lilia_platform::send_desktop_notification_with_tag(
                    title,
                    &body,
                    Some(conversation_id),
                );
            }
        }
        self.refresh_global_pending_interactions(window_id, None);

        if is_background_conversation {
            if cancelled {
                self.show_toast(
                    store,
                    "info",
                    format!("后台会话「{conversation_title}」已停止生成"),
                );
            } else if let Some(err_msg) = error {
                self.show_toast(
                    store,
                    "danger",
                    format!("后台会话「{conversation_title}」执行失败：{err_msg}"),
                );
            } else if status_note.as_deref() == Some("等待工具审批") {
                self.show_toast(
                    store,
                    "warning",
                    format!("后台会话「{conversation_title}」需要工具审批"),
                );
            } else if status_note.as_deref() == Some("等待用户交互") {
                self.show_toast(
                    store,
                    "warning",
                    format!("后台会话「{conversation_title}」等待你的确认或回复"),
                );
            } else {
                self.show_toast(
                    store,
                    "success",
                    format!("后台会话「{conversation_title}」已完成回复"),
                );
            }
        } else if cancelled {
            self.show_toast(store, "info", "已停止生成");
        } else if let Some(err_msg) = error {
            self.show_toast(store, "danger", err_msg);
        }

        let steered = self
            .composer
            .steer_queued_conversation_ids
            .remove(conversation_id);
        let has_queued = self
            .persistence
            .queued_prompts()
            .get(conversation_id)
            .is_some_and(|queue| !queue.is_empty());
        if ((completed_cleanly && !cancelled) || steered)
            && !has_error
            && has_queued
            && !is_archived_conversation
        {
            let has_blocking_for_conversation =
                if let Ok(parsed_conversation) = ConversationId::new(conversation_id) {
                    let guard = self.harness_read();
                    let pending_interactions = guard
                        .conversation_pending_interactions(&parsed_conversation)
                        .map(|list| !list.is_empty())
                        .unwrap_or(false);
                    let pending_approvals = guard
                        .conversation_trajectory(&parsed_conversation)
                        .map(|view| view.pending_approval_count() > 0)
                        .unwrap_or(false);
                    pending_interactions || pending_approvals
                } else {
                    false
                };
            if !has_blocking_for_conversation && self.harness_read().has_registered_provider() {
                let next_item = self
                    .persistence
                    .queued_prompts_mut()
                    .get_mut(conversation_id)
                    .and_then(|queue| (!queue.is_empty()).then(|| queue.remove(0)));
                if self
                    .persistence
                    .queued_prompts()
                    .get(conversation_id)
                    .is_some_and(Vec::is_empty)
                {
                    self.persistence
                        .queued_prompts_mut()
                        .remove(conversation_id);
                }
                if let Some(item) = next_item {
                    self.persist_drafts_sync();
                    if !is_background_conversation {
                        self.sync_active_queued_prompts_to_store(store, &active_conversation);
                    }
                    if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
                        let _ = self.dispatch_queued_prompt_async(
                            window_id,
                            cx,
                            &dispatch_ctx,
                            conversation_id,
                            item,
                        );
                    } else {
                        let _ =
                            self.dispatch_queued_prompt_sync(window_id, cx, conversation_id, item);
                    }
                }
            }
        } else if completed_cleanly
            && !cancelled
            && !has_error
            && !self.composer.pending_cli_prompts.is_empty()
            && self.harness_read().has_registered_provider()
            && let Some(next_cli) = self.composer.pending_cli_prompts.front().cloned()
        {
            if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
                dispatch_ctx.dispatch(ShellMsg::ApplyPendingCliPrompt(next_cli).into());
            } else {
                let _ = self.apply_pending_cli_prompt(window_id, cx, None, &next_cli);
            }
        }
        self.directory_may_be_free(window_id, cx)?;
        self.sync_breadcrumb(window_id, cx)?;
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn maybe_flush_stream_deltas(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        force: bool,
    ) -> Result<(), DesktopError> {
        if self.timers.pending_stream_deltas.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        let interval = crate::app::STREAM_FLUSH_INTERVAL;
        let should_flush = force
            || self
                .timers
                .last_stream_flush
                .is_none_or(|prev| now.saturating_duration_since(prev) >= interval);
        if should_flush {
            self.flush_pending_stream_deltas(window_id, cx)
        } else {
            let next_at = self
                .timers
                .last_stream_flush
                .map(|prev| prev + interval)
                .unwrap_or_else(|| now + interval);
            self.timers.stream_flush_at = Some(match self.timers.stream_flush_at {
                Some(existing) => existing.min(next_at),
                None => next_at,
            });
            Ok(())
        }
    }

    /// Keeps the interval since the last flush open however long a test takes to go on.
    #[cfg(test)]
    pub(crate) fn hold_stream_flush(&mut self) {
        self.timers.last_stream_flush = Some(Instant::now() + Duration::from_secs(3600));
    }

    pub(crate) fn flush_pending_stream_deltas(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        if self.timers.pending_stream_deltas.is_empty() {
            self.timers.stream_flush_at = None;
            return Ok(());
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        // What runs in another window is shown there.
        let (pending, elsewhere): (HashMap<String, PendingStreamDelta>, _) =
            std::mem::take(&mut self.timers.pending_stream_deltas)
                .into_iter()
                .partition(|(id, _)| {
                    Self::is_conversation_generating(store, id)
                        || !self
                            .windows
                            .values()
                            .any(|session| Self::is_conversation_generating(session.store, id))
                });
        self.timers.pending_stream_deltas = elsewhere;
        let now = Instant::now();
        self.timers.stream_flush_at =
            (!self.timers.pending_stream_deltas.is_empty()).then(|| now + STREAM_FLUSH_INTERVAL);
        self.timers.last_stream_flush = Some(now);
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let mut streams = store.conversation().live().live_streams().get_untracked();
        let mut image_texts = Vec::new();
        let mut changed = false;
        for (conversation_id, delta) in pending {
            if delta.is_empty() {
                continue;
            }
            if !Self::is_conversation_generating(store, &conversation_id) {
                continue;
            }
            changed = true;
            let entry = streams
                .entry(conversation_id.clone())
                .or_insert_with(|| LiveConversationStreamState::empty(conversation_id.clone()));
            for chunk in delta.chunks {
                match chunk.kind {
                    crate::app::PendingStreamChunkKind::Reasoning => {
                        entry.push_reasoning_delta(&chunk.text);
                    }
                    crate::app::PendingStreamChunkKind::Reply => {
                        entry.push_reply_delta(&chunk.text);
                        if conversation_id == active_conversation
                            && entry.reply_text.contains("![")
                            && (chunk.text.contains(')') || chunk.text.contains('\n'))
                        {
                            image_texts.push(entry.reply_text.clone());
                        }
                    }
                }
            }
        }
        if changed {
            store.conversation().live().live_streams().set(streams);
            if !image_texts.is_empty() {
                self.schedule_inline_markdown_images(window_id, None, &image_texts);
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }
}

pub(super) fn summarize_tool_input(tool_name: &str, input: &serde_json::Value) -> String {
    let primary = input
        .get("path")
        .or_else(|| input.get("file_path"))
        .or_else(|| input.get("command"))
        .or_else(|| input.get("query"))
        .or_else(|| input.get("url"))
        .or_else(|| input.get("pattern"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match primary {
        Some(val) => {
            let truncated: String = val.chars().take(64).collect();
            if val.chars().count() > 64 {
                format!("{tool_name}: {truncated}…")
            } else {
                format!("{tool_name}: {truncated}")
            }
        }
        None => tool_name.to_owned(),
    }
}

pub(crate) fn is_tool_summary_explicit_failure(summary: &str) -> bool {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("error:")
        || lower.starts_with("error：")
        || lower.starts_with("failed:")
        || lower.starts_with("failed：")
        || lower.starts_with("tool execution failed")
        || lower.starts_with("execution failed")
        || lower.contains("\"is_error\":true")
        || lower.contains("\"is_error\": true")
        || trimmed.starts_with("操作已被权限策略阻止")
        || trimmed.starts_with("工具执行失败")
}

pub(super) fn attached_files(editor: Option<&EditorContext>) -> Vec<TimelineAttachedFile> {
    editor
        .map(|editor| editor.files.clone())
        .unwrap_or_default()
}
