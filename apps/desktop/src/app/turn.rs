use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lilia_harness::{
    AgentEvent, AskUserAnswer, ContextCompactionReport, HarnessError, InteractionRequest,
    LiveTerminalChunk, ModelStreamEvent, PermissionDecision, PermissionDecisionKind,
    PermissionRule, PermissionRuleAction, ReasoningEffort, TaskId, TaskStreamHandle,
    TerminalStreamKind, approve_plan_resolution, build_ask_user_resolution,
    cancel_interaction_resolution, parse_ask_user_form, parse_plan_submission,
    reject_plan_with_feedback_resolution,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{AppContext, DiffHunk, DiffLine, Entity, NativeMarkdown, OverlayHost};
use nana_ui_platform::WindowId;

use crate::composer::{
    attachments_to_content_parts, expand_prompt_mentions_with_mcp, format_mcp_resource_value,
    format_prompt_with_attachments, parse_slash_command, unrecognized_slash_command,
};
use crate::messages::{ConversationMsg, DesktopMessage, SettingsMsg, ShellMsg, TerminalBrowserMsg};
use crate::store::{
    AskUserCardRow, AskUserOptionRow, AskUserQuestionRow, ConversationStoreStoreFields,
    LiveTaskStreamState, LiveToolCallRow, PlanReviewCardRow, PlanStepRow, SettingsStoreStoreFields,
    ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStoreStoreFields,
    has_blocking_interaction_untracked, lilia_permission_mode_key, parse_lilia_permission_mode,
    permission_mode_label_zh,
};
use crate::timeline::{StepKind, TimelineRole};

use super::file_dialog::FileDialogPurpose;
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
                if context.is_some() {
                    self.request_file_dialog(window_id, FileDialogPurpose::ComposerAttachments);
                }
                Ok(())
            }
            ConversationMsg::AttachComposerFiles(paths) => self
                .attach_composer_files_with_ctx(window_id, cx, context, paths)
                .map(|_| ()),
            ConversationMsg::PasteClipboardAttachments => self
                .paste_clipboard_attachments_with_ctx(window_id, cx, context)
                .map(|_| ()),
            ConversationMsg::AttachmentsPrepared { rows, toast } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    if !rows.is_empty() {
                        let mut attachments =
                            store.conversation().composer_attachments().get_untracked();
                        attachments.extend(rows.iter().cloned());
                        store.conversation().composer_attachments().set(attachments);
                        self.persist_drafts_sync();
                        self.schedule_attachment_thumbnails(window_id, context, &rows);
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
            ConversationMsg::EditQueuedPrompt(item_id) => {
                self.edit_queued_prompt(window_id, cx, &item_id)
            }
            ConversationMsg::CancelQueuedPrompt(item_id) => {
                self.cancel_queued_prompt(window_id, cx, &item_id)
            }
            ConversationMsg::SteerQueuedPrompt(item_id) => {
                self.steer_queued_prompt(window_id, cx, context, &item_id)
            }
            ConversationMsg::StreamReasoningDelta { task_id, delta } => {
                self.handle_stream_reasoning_delta(window_id, cx, &task_id, &delta)
            }
            ConversationMsg::StreamTextDelta { task_id, delta } => {
                self.handle_stream_text_delta(window_id, cx, &task_id, &delta)
            }
            ConversationMsg::StreamStatusNote { task_id, note } => {
                self.handle_stream_status_note(window_id, cx, &task_id, &note)
            }
            ConversationMsg::StreamToolCallStarted {
                task_id,
                call_id,
                tool_name,
                summary,
            } => self.handle_stream_tool_call_started(
                window_id, &task_id, &call_id, &tool_name, &summary, cx,
            ),
            ConversationMsg::StreamToolCallFinished {
                task_id,
                call_id,
                ok,
                detail,
            } => self
                .handle_stream_tool_call_finished(window_id, &task_id, &call_id, ok, &detail, cx),
            ConversationMsg::TurnFinished {
                task_id,
                status_note,
                error,
                cancelled,
                completed_cleanly,
            } => self.handle_turn_finished(
                window_id,
                cx,
                &task_id,
                status_note,
                error,
                cancelled,
                completed_cleanly,
            ),
            ConversationMsg::StopGeneration => self.stop_generation(window_id, cx),
            ConversationMsg::StopTaskGeneration(task_id) => {
                self.stop_task_generation(window_id, cx, &task_id)
            }
            ConversationMsg::TogglePlanMode => self.toggle_plan_mode(window_id, cx),
            ConversationMsg::CompactActiveSession => {
                self.compact_active_session_with_ctx(window_id, cx, context)
            }
            ConversationMsg::CompactSessionCompleted { task_id, result } => {
                self.handle_compact_session_completed(window_id, cx, &task_id, result)
            }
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
                self.retry_timeline_entry(window_id, cx, context, &row_id)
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
            ConversationMsg::RequestRestoreCodeCheckpoint(turn_id) => {
                self.request_restore_code_checkpoint(window_id, cx, context, &turn_id)
            }
            ConversationMsg::SetCheckpointRewindConversation(rewind) => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .conversation()
                        .checkpoint_restore_rewind_conversation()
                        .set(rewind);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            ConversationMsg::ConfirmRestoreCodeCheckpoint {
                turn_id,
                rewind_conversation,
            } => self.confirm_restore_code_checkpoint(
                window_id,
                cx,
                context,
                &turn_id,
                rewind_conversation,
            ),
            ConversationMsg::CloseCheckpointRestoreDialog => {
                self.close_checkpoint_restore_dialog(window_id, cx)
            }
            ConversationMsg::MarkCheckpointRestoreDialogClosed => {
                self.mark_checkpoint_restore_dialog_closed(window_id, cx)
            }
            ConversationMsg::CodeCheckpointPreviewLoaded {
                task_id,
                turn_id,
                reverted_turns,
                files,
                diff_summary,
                error,
            } => self.handle_code_checkpoint_preview_loaded(
                window_id,
                cx,
                &task_id,
                &turn_id,
                reverted_turns,
                files,
                diff_summary,
                error,
            ),
            ConversationMsg::CodeCheckpointRestored {
                task_id,
                turn_id,
                rewind_conversation,
                result,
            } => self.handle_code_checkpoint_restored(
                window_id,
                cx,
                context,
                &task_id,
                &turn_id,
                rewind_conversation,
                result,
            ),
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
                let reason = if !approved {
                    self.windows.get(&window_id).and_then(|s| {
                        s.store
                            .conversation()
                            .approval_rejection_reasons()
                            .get_untracked()
                            .get(&action_id)
                            .map(|r| r.trim().to_owned())
                            .filter(|r| !r.is_empty())
                    })
                } else {
                    None
                };
                let resolution = ApprovalResolution {
                    session_id,
                    turn_id,
                    action_id,
                    version,
                    approved,
                };
                match context {
                    Some(ctx) => self
                        .start_async_approval_with_reason(window_id, cx, ctx, resolution, reason),
                    None => self.resolve_approval_with_reason(window_id, cx, resolution, reason),
                }
            }
            ConversationMsg::SetApprovalRejectionReason { action_id, reason } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let mut map = session
                        .store
                        .conversation()
                        .approval_rejection_reasons()
                        .get_untracked();
                    if reason.is_empty() {
                        map.remove(&action_id);
                    } else {
                        map.insert(action_id, reason);
                    }
                    session
                        .store
                        .conversation()
                        .approval_rejection_reasons()
                        .set(map);
                }
                Ok(())
            }
            ConversationMsg::ResolveApprovalWithReason {
                session_id,
                turn_id,
                action_id,
                version,
                approved,
                reason,
            } => {
                let resolution = ApprovalResolution {
                    session_id,
                    turn_id,
                    action_id,
                    version,
                    approved,
                };
                let cleaned_reason = reason
                    .map(|r| r.trim().to_owned())
                    .filter(|r| !r.is_empty());
                match context {
                    Some(ctx) => self.start_async_approval_with_reason(
                        window_id,
                        cx,
                        ctx,
                        resolution,
                        cleaned_reason,
                    ),
                    None => {
                        self.resolve_approval_with_reason(window_id, cx, resolution, cleaned_reason)
                    }
                }
            }
            ConversationMsg::ToggleLiveToolExpand(call_id) => {
                if let Some(session) = self.windows.get(&window_id) {
                    let conv = session.store.conversation();
                    let mut ids = conv.expanded_live_tool_ids().get_untracked();
                    if ids.iter().any(|id| id == &call_id) {
                        ids.retain(|id| id != &call_id);
                    } else {
                        ids.push(call_id);
                    }
                    conv.expanded_live_tool_ids().set(ids);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            ConversationMsg::InspectLiveTool {
                tool_name,
                summary,
                detail,
            } => self.inspect_live_tool(window_id, cx, &tool_name, &summary, &detail),
            ConversationMsg::ExportConversationMarkdown => {
                self.export_conversation_markdown(window_id, cx, context)
            }
            ConversationMsg::MarkdownExportPrepared {
                markdown,
                file_name,
            } => {
                if context.is_some() {
                    self.request_file_dialog(
                        window_id,
                        FileDialogPurpose::MarkdownExport {
                            markdown,
                            file_name,
                        },
                    );
                }
                Ok(())
            }
            ConversationMsg::MarkdownExportCompleted { result } => {
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    match result {
                        Ok(Some(path)) => {
                            self.show_toast(store, "success", format!("已导出对话：{path}"));
                        }
                        Ok(None) => {}
                        Err(err) => {
                            self.show_toast(store, "danger", format!("导出对话失败：{err}"));
                        }
                    }
                    self.sync_window_toast(window_id, cx)?;
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            ConversationMsg::OpenArtifactPreview {
                title,
                kind,
                source,
            } => self.open_artifact_preview(window_id, cx, &title, &kind, &source),
            ConversationMsg::OpenArtifactInBrowser { kind, source } => {
                self.open_artifact_in_browser(window_id, cx, &kind, &source)
            }
            ConversationMsg::CloseArtifactPreview => self.close_artifact_preview(window_id, cx),
            ConversationMsg::MarkArtifactPreviewClosed => {
                self.mark_artifact_preview_closed(window_id, cx)
            }
            ConversationMsg::ResetPromptHistoryCursor => {
                self.prompt_history_cursor = None;
                self.draft_persist_at = Some(Instant::now() + Duration::from_millis(800));
                Ok(())
            }
            ConversationMsg::GlobalUsageLoaded(overview) => {
                if let Some(session) = self.windows.get(&window_id)
                    && session.store.conversation().global_usage().get_untracked() != *overview
                {
                    session.store.conversation().global_usage().set(*overview);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            ConversationMsg::AllowToolForSession {
                session_id,
                turn_id,
                action_id,
                version,
                tool,
            } => {
                let resolution = ApprovalResolution {
                    session_id,
                    turn_id,
                    action_id,
                    version,
                    approved: true,
                };
                self.allow_tool_for_session_and_approve(window_id, cx, context, resolution, &tool)
            }
            ConversationMsg::AllowToolDurablyAndApprove {
                session_id,
                turn_id,
                action_id,
                version,
                tool,
                pattern,
            } => {
                let resolution = ApprovalResolution {
                    session_id,
                    turn_id,
                    action_id,
                    version,
                    approved: true,
                };
                self.allow_tool_durably_and_approve(
                    window_id,
                    cx,
                    context,
                    resolution,
                    &tool,
                    pattern.as_deref(),
                )
            }
            ConversationMsg::AddDurablePermissionRule { tool, pattern } => {
                self.add_durable_permission_rule(window_id, cx, &tool, pattern.as_deref())
            }
            ConversationMsg::RemoveDurablePermissionRule(rule_id) => {
                self.remove_durable_permission_rule(window_id, cx, &rule_id)
            }
            ConversationMsg::ApproveAllPending => self.approve_all_pending(window_id, cx, context),
            ConversationMsg::SetTaskPermissionMode(mode_key) => {
                self.set_task_permission_mode(window_id, cx, &mode_key)
            }
            ConversationMsg::SetTaskModelOverride { provider_id, model } => {
                self.set_task_model_override(window_id, cx, provider_id, model)
            }
            ConversationMsg::SetTaskReasoningEffort(effort_key) => {
                self.set_task_reasoning_effort(window_id, cx, &effort_key)
            }
            ConversationMsg::CopyMarkdownCode(code) => {
                self.copy_markdown_code(window_id, cx, &code)
            }
            ConversationMsg::OpenConversationSearch => self.open_conversation_search(window_id, cx),
            ConversationMsg::CloseConversationSearch => {
                self.close_conversation_search(window_id, cx)
            }
            ConversationMsg::SetConversationSearchQuery(query) => {
                self.set_conversation_search_query(window_id, cx, query)
            }
            ConversationMsg::NextConversationSearchMatch => {
                self.step_conversation_search_match(window_id, cx, 1)
            }
            ConversationMsg::PrevConversationSearchMatch => {
                self.step_conversation_search_match(window_id, cx, -1)
            }
            ConversationMsg::OpenAttachmentPreview { path, title } => {
                self.open_markdown_image_lightbox(window_id, cx, context, &path, &title)
            }
            ConversationMsg::InlineImagesDecoded(items) => {
                self.handle_inline_images_decoded(window_id, cx, items)
            }
            ConversationMsg::AttachmentThumbnailsDecoded(items) => {
                self.handle_attachment_thumbnails_decoded(window_id, cx, items)
            }
            ConversationMsg::ActivateMarkdownLink(url) => {
                self.activate_markdown_link(window_id, cx, context, &url)
            }
            ConversationMsg::OpenMarkdownImage { source, alt } => {
                self.open_markdown_image_lightbox(window_id, cx, context, &source, &alt)
            }
            ConversationMsg::MarkdownImageLightboxReady {
                title,
                width,
                height,
                rgba,
            } => {
                self.finish_open_markdown_image_lightbox(window_id, cx, title, width, height, &rgba)
            }
            ConversationMsg::OpenMarkdownDiagram { source } => {
                self.open_markdown_diagram_lightbox(window_id, cx, &source)
            }
            ConversationMsg::CloseMarkdownLightbox => self.close_markdown_lightbox(window_id, cx),
            ConversationMsg::MarkMarkdownLightboxClosed => {
                self.mark_markdown_lightbox_closed(window_id, cx)
            }
            ConversationMsg::UseSkillInComposer(name) => {
                self.use_skill_in_composer(window_id, cx, &name)?;
                self.focus_composer(window_id, cx);
                Ok(())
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

    pub(super) fn is_task_generating(
        store: nana_ui::runtime::view::Store<crate::store::WorkbenchStore>,
        task_id: &str,
    ) -> bool {
        !task_id.is_empty()
            && store
                .conversation()
                .generating_task_ids()
                .get_untracked()
                .iter()
                .any(|id| id == task_id)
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
        let active_task = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &active_task) {
            return self.enqueue_active_composer_prompt(window_id, cx);
        }
        let prompt = store.conversation().draft_prompt().get_untracked();
        let trimmed_prompt = prompt.trim();
        if trimmed_prompt.is_empty() {
            self.show_toast(store, "warning", "请先输入任务指令后再发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let attachments_empty = store
            .conversation()
            .composer_attachments()
            .get_untracked()
            .is_empty();
        if attachments_empty && !store.shell().active_tab().get_untracked().is_full_page() {
            if self.execute_slash_command(window_id, cx, None, trimmed_prompt)? {
                return Ok(());
            }
            let skills = store.conversation().discovered_skills().get_untracked();
            if let Some(unknown) = unrecognized_slash_command(trimmed_prompt, &skills) {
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

        if !self.harness_read().has_registered_provider() {
            if !store.shell().providers_initialized().get_untracked() {
                self.queue_pending_provider_init_action(
                    crate::app::PendingProviderInitAction::SyncSubmit { window_id },
                );
                self.show_toast(store, "info", "正在初始化模型服务，就绪后将自动发送...");
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
            store.settings().provider_ready().set(false);
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "尚未配置模型服务，请先在设置中添加模型服务",
            ))));
        }

        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        let (project_id, task_id) = if current_task.is_empty() {
            let (pid, tid, _, _) = self.create_bound_task(&current_project)?;
            (pid, tid)
        } else {
            (current_project, current_task)
        };

        let workspace_root = self.active_workspace_root(store)?;
        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let guard = self.harness_read();
        let expanded_prompt =
            expand_prompt_mentions_with_mcp(&prompt, workspace_root.as_deref(), |server, uri| {
                guard
                    .read_mcp_resource(server, uri)
                    .map(|val| format_mcp_resource_value(&val))
                    .map_err(|e| e.to_string())
            });
        let _result = guard.run_task_prompt(&parsed_task, &expanded_prompt)?;
        drop(guard);
        self.record_prompt_history(&prompt);
        store.conversation().draft_prompt().set(String::new());
        self.task_drafts.remove(&task_id);
        self.persist_drafts_sync();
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

    pub(super) fn sync_active_queued_prompts_to_store(
        &self,
        store: nana_ui::runtime::view::Store<crate::store::WorkbenchStore>,
        active_task_id: &str,
    ) {
        let next = if active_task_id.is_empty() {
            Vec::new()
        } else {
            self.queued_prompts
                .get(active_task_id)
                .cloned()
                .unwrap_or_default()
        };
        if store.conversation().queued_prompts().get_untracked() != next {
            store.conversation().queued_prompts().set(next);
        }
    }

    pub fn enqueue_active_composer_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if has_blocking_interaction_untracked(store) {
            self.show_toast(store, "warning", "请先处理当前待确认的审批或交互请求");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if store
            .conversation()
            .editing_user_turn_index()
            .get_untracked()
            .is_some()
        {
            self.show_toast(store, "warning", "正在生成回复，暂不支持编辑历史消息");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let active_task = store.shell().active_task_id().get_untracked();
        if active_task.is_empty() {
            return Ok(());
        }
        let raw_prompt = store.conversation().draft_prompt().get_untracked();
        let attachments = store.conversation().composer_attachments().get_untracked();
        if raw_prompt.trim().is_empty() && attachments.is_empty() {
            self.show_toast(store, "warning", "请先输入任务指令后再发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let seq = self.next_queued_prompt_seq.fetch_add(1, Ordering::Relaxed);
        let item = crate::store::QueuedPromptItem {
            id: format!("queue-{seq}"),
            prompt: raw_prompt,
            attachments,
        };
        self.queued_prompts
            .entry(active_task.clone())
            .or_default()
            .push(item);
        store.conversation().draft_prompt().set(String::new());
        store.conversation().composer_attachments().set(Vec::new());
        self.task_drafts.remove(&active_task);
        self.persist_drafts_sync();
        self.sync_active_queued_prompts_to_store(store, &active_task);
        self.show_toast(store, "info", "已加入待发送队列，当前回复完成后将自动发送");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn edit_queued_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        item_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_task = store.shell().active_task_id().get_untracked();
        if active_task.is_empty() {
            return Ok(());
        }
        let removed = if let Some(queue) = self.queued_prompts.get_mut(&active_task) {
            let item = queue
                .iter()
                .position(|entry| entry.id == item_id)
                .map(|pos| queue.remove(pos));
            if queue.is_empty() {
                self.queued_prompts.remove(&active_task);
            }
            item
        } else {
            None
        };
        let Some(item) = removed else {
            return Ok(());
        };
        let existing_draft = store.conversation().draft_prompt().get_untracked();
        let next_draft = if existing_draft.trim().is_empty() {
            item.prompt
        } else if item.prompt.trim().is_empty() {
            existing_draft
        } else {
            format!("{}\n\n{}", item.prompt, existing_draft)
        };
        store.conversation().draft_prompt().set(next_draft);
        if !item.attachments.is_empty() {
            let mut next_attachments = store.conversation().composer_attachments().get_untracked();
            next_attachments.extend(item.attachments);
            store
                .conversation()
                .composer_attachments()
                .set(next_attachments);
        }
        self.persist_drafts_sync();
        self.sync_active_queued_prompts_to_store(store, &active_task);
        cx.flush_reactive()?;
        self.focus_composer(window_id, cx);
        Ok(())
    }

    pub fn cancel_queued_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        item_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_task = store.shell().active_task_id().get_untracked();
        if active_task.is_empty() {
            return Ok(());
        }
        let removed = if let Some(queue) = self.queued_prompts.get_mut(&active_task) {
            let item = queue
                .iter()
                .position(|entry| entry.id == item_id)
                .map(|pos| queue.remove(pos));
            if queue.is_empty() {
                self.queued_prompts.remove(&active_task);
            }
            item
        } else {
            None
        };
        if let Some(item) = removed {
            let removed_paths: Vec<String> = item
                .attachments
                .into_iter()
                .map(|att| att.stored_path)
                .collect();
            if !removed_paths.is_empty() {
                let attachments_root =
                    crate::composer::attachments_dir(self.harness_read().paths().home());
                std::thread::spawn(move || {
                    if let Ok(sandbox) = lilia_harness::WorkspaceSandbox::new(&attachments_root) {
                        for stored in removed_paths {
                            if let Some(file_name) = std::path::Path::new(&stored)
                                .file_name()
                                .and_then(|n| n.to_str())
                                && let Ok(resolved) = sandbox.resolve_existing(file_name)
                            {
                                let _ = std::fs::remove_file(&resolved);
                            }
                        }
                    }
                });
            }
            self.persist_drafts_sync();
            self.sync_active_queued_prompts_to_store(store, &active_task);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(super) fn steer_queued_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        item_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if has_blocking_interaction_untracked(store) {
            self.show_toast(store, "warning", "请先处理当前待确认的审批或交互请求");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let active_task = store.shell().active_task_id().get_untracked();
        if active_task.is_empty() {
            return Ok(());
        }
        let moved = if let Some(queue) = self.queued_prompts.get_mut(&active_task) {
            if let Some(pos) = queue.iter().position(|entry| entry.id == item_id) {
                let item = queue.remove(pos);
                queue.insert(0, item);
                true
            } else {
                false
            }
        } else {
            false
        };
        if !moved {
            return Ok(());
        }
        self.persist_drafts_sync();
        self.sync_active_queued_prompts_to_store(store, &active_task);
        if Self::is_task_generating(store, &active_task) {
            self.steer_queued_task_ids.insert(active_task.clone());
            self.stop_task_generation(window_id, cx, &active_task)?;
            self.show_toast(store, "info", "正在中断当前步骤以立即发送排队消息...");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let next_item = self
            .queued_prompts
            .get_mut(&active_task)
            .and_then(|queue| (!queue.is_empty()).then(|| queue.remove(0)));
        if self
            .queued_prompts
            .get(&active_task)
            .is_some_and(Vec::is_empty)
        {
            self.queued_prompts.remove(&active_task);
        }
        self.persist_drafts_sync();
        self.sync_active_queued_prompts_to_store(store, &active_task);
        if let Some(item) = next_item {
            if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
                self.dispatch_queued_prompt_async(
                    window_id,
                    cx,
                    &dispatch_ctx,
                    &active_task,
                    item,
                )?;
            } else {
                self.dispatch_queued_prompt_sync(window_id, cx, &active_task, item)?;
            }
        }
        Ok(())
    }

    fn workspace_root_for_task(&self, task_id: &str) -> Option<std::path::PathBuf> {
        let guard = self.harness_read();
        let tasks = guard.list_tasks().ok()?;
        let project_id = tasks
            .iter()
            .find(|t| t.id.as_str() == task_id)
            .and_then(|t| t.project_id.as_ref())?;
        let projects = guard.list_projects().ok()?;
        projects
            .iter()
            .find(|p| &p.id == project_id)
            .and_then(super::coding::project_workspace_root)
    }

    fn dispatch_queued_prompt_async(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        task_id: &str,
        item: crate::store::QueuedPromptItem,
    ) -> Result<(), DesktopError> {
        let trimmed_raw = item.prompt.trim().to_owned();
        let attachments = item.attachments.clone();
        if attachments.is_empty() && trimmed_raw.starts_with('/') {
            let is_active_task = self
                .windows
                .get(&window_id)
                .is_some_and(|s| s.store.shell().active_task_id().get_untracked() == task_id);
            let skills = self
                .windows
                .get(&window_id)
                .map(|s| s.store.conversation().discovered_skills().get_untracked())
                .unwrap_or_default();
            if is_active_task
                && parse_slash_command(&trimmed_raw, &skills).is_some()
                && self.execute_slash_command(window_id, cx, Some(context), &trimmed_raw)?
            {
                self.persist_drafts_sync();
                return Ok(());
            }
        }
        let workspace_root = self.workspace_root_for_task(task_id);
        let parts = attachments_to_content_parts(&attachments);
        let spawn_res = self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id.to_owned(),
            "正在发送排队消息...",
            move |exec, tid| {
                let expanded_raw = expand_prompt_mentions_with_mcp(
                    &trimmed_raw,
                    workspace_root.as_deref(),
                    |server, uri| {
                        exec.read_mcp_resource(server, uri)
                            .map(|val| format_mcp_resource_value(&val))
                            .map_err(|e| e.to_string())
                    },
                );
                let effective_prompt = format_prompt_with_attachments(&expanded_raw, &attachments);
                exec.run_task_prompt_with_parts(tid, &effective_prompt, parts)
            },
        );
        if spawn_res.is_err() {
            self.queued_prompts
                .entry(task_id.to_owned())
                .or_default()
                .insert(0, item);
            self.persist_drafts_sync();
            if let Some(session) = self.windows.get(&window_id) {
                let active_task = session.store.shell().active_task_id().get_untracked();
                self.sync_active_queued_prompts_to_store(session.store, &active_task);
            }
        } else {
            self.record_prompt_history(&item.prompt);
            self.persist_drafts_sync();
        }
        spawn_res
    }

    pub(crate) fn dispatch_queued_prompt_sync(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        item: crate::store::QueuedPromptItem,
    ) -> Result<(), DesktopError> {
        let trimmed_raw = item.prompt.trim().to_owned();
        if item.attachments.is_empty() && trimmed_raw.starts_with('/') {
            let is_active_task = self
                .windows
                .get(&window_id)
                .is_some_and(|s| s.store.shell().active_task_id().get_untracked() == task_id);
            let skills = self
                .windows
                .get(&window_id)
                .map(|s| s.store.conversation().discovered_skills().get_untracked())
                .unwrap_or_default();
            if is_active_task
                && parse_slash_command(&trimmed_raw, &skills).is_some()
                && self.execute_slash_command(window_id, cx, None, &trimmed_raw)?
            {
                self.persist_drafts_sync();
                return Ok(());
            }
        }
        let workspace_root = self.workspace_root_for_task(task_id);
        let parsed_task = TaskId::new(task_id).map_err(HarnessError::from)?;
        let run_res = {
            let guard = self.harness_read();
            let expanded_raw = expand_prompt_mentions_with_mcp(
                &trimmed_raw,
                workspace_root.as_deref(),
                |server, uri| {
                    guard
                        .read_mcp_resource(server, uri)
                        .map(|val| format_mcp_resource_value(&val))
                        .map_err(|e| e.to_string())
                },
            );
            let effective_prompt = format_prompt_with_attachments(&expanded_raw, &item.attachments);
            let parts = attachments_to_content_parts(&item.attachments);
            guard.run_task_prompt_with_parts(&parsed_task, &effective_prompt, parts)
        };
        if let Err(err) = run_res {
            self.queued_prompts
                .entry(task_id.to_owned())
                .or_default()
                .insert(0, item);
            self.persist_drafts_sync();
            if let Some(session) = self.windows.get(&window_id) {
                let active_task = session.store.shell().active_task_id().get_untracked();
                self.sync_active_queued_prompts_to_store(session.store, &active_task);
            }
            return Err(DesktopError::Harness(err));
        }
        self.record_prompt_history(&item.prompt);
        self.persist_drafts_sync();
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            let active_project = store.shell().active_project_id().get_untracked();
            let active_task = store.shell().active_task_id().get_untracked();
            let sync_task = if active_task.is_empty() {
                task_id
            } else {
                active_task.as_str()
            };
            self.sync_store_from_harness(
                store,
                (!active_project.is_empty()).then_some(active_project.as_str()),
                Some(sync_task),
                None,
            )?;
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn request_restore_code_checkpoint(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        turn_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_task = store.shell().active_task_id().get_untracked();
        if active_task.is_empty() {
            return Ok(());
        }
        if Self::is_task_generating(store, &active_task) {
            self.show_toast(
                store,
                "warning",
                "当前会话正在生成回复，请等待完成或停止后再恢复代码",
            );
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let fallback_files = self
            .active_task_checkpoints
            .iter()
            .find(|cp| cp.turn_id == turn_id)
            .map(|cp| cp.files.clone())
            .unwrap_or_default();
        let conv = store.conversation();
        conv.checkpoint_restore_turn_id().set(turn_id.to_owned());
        conv.checkpoint_restore_reverted_turns().set(Vec::new());
        conv.checkpoint_restore_files().set(fallback_files);
        conv.checkpoint_restore_diff_summary().set(String::new());
        conv.checkpoint_restore_error().set(String::new());
        conv.checkpoint_restore_rewind_conversation().set(false);
        conv.checkpoint_restore_loading().set(true);
        conv.checkpoint_restore_open().set(true);
        let shell = session.shell;
        let dialog = session.checkpoint_restore_dialog;
        cx.flush_reactive()?;
        if let Some(overlay_id) = cx.read(shell, |s| s.overlay)? {
            let _ = cx.activate_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id), dialog);
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            let task_id_owned = active_task.clone();
            let turn_id_owned = turn_id.to_owned();
            std::thread::spawn(move || {
                let res =
                    preview_task_checkpoint_via_harness(&harness, &task_id_owned, &turn_id_owned);
                let msg = match res {
                    Ok((reverted_turns, files, diff_summary)) => {
                        ConversationMsg::CodeCheckpointPreviewLoaded {
                            task_id: task_id_owned,
                            turn_id: turn_id_owned,
                            reverted_turns,
                            files,
                            diff_summary,
                            error: None,
                        }
                    }
                    Err(err) => ConversationMsg::CodeCheckpointPreviewLoaded {
                        task_id: task_id_owned,
                        turn_id: turn_id_owned,
                        reverted_turns: Vec::new(),
                        files: Vec::new(),
                        diff_summary: String::new(),
                        error: Some(err),
                    },
                };
                dispatch_ctx.dispatch(msg.into());
            });
            return Ok(());
        }
        let harness = self.harness_arc();
        match preview_task_checkpoint_via_harness(&harness, &active_task, turn_id) {
            Ok((reverted_turns, files, diff_summary)) => self
                .handle_code_checkpoint_preview_loaded(
                    window_id,
                    cx,
                    &active_task,
                    turn_id,
                    reverted_turns,
                    files,
                    diff_summary,
                    None,
                ),
            Err(err) => self.handle_code_checkpoint_preview_loaded(
                window_id,
                cx,
                &active_task,
                turn_id,
                Vec::new(),
                Vec::new(),
                String::new(),
                Some(err),
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_code_checkpoint_preview_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        turn_id: &str,
        reverted_turns: Vec<String>,
        files: Vec<String>,
        diff_summary: String,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_task_id().get_untracked() != task_id
            || store
                .conversation()
                .checkpoint_restore_turn_id()
                .get_untracked()
                != turn_id
        {
            return Ok(());
        }
        let conv = store.conversation();
        conv.checkpoint_restore_loading().set(false);
        conv.checkpoint_restore_reverted_turns().set(reverted_turns);
        if !files.is_empty() {
            conv.checkpoint_restore_files().set(files);
        }
        conv.checkpoint_restore_diff_summary().set(diff_summary);
        conv.checkpoint_restore_error()
            .set(error.unwrap_or_default());
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn close_checkpoint_restore_dialog(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let dialog_id = session.checkpoint_restore_dialog.stable_id();
        if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(dialog_id) {
                let _ = cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id));
            }
        }
        self.mark_checkpoint_restore_dialog_closed(window_id, cx)
    }

    pub(super) fn mark_checkpoint_restore_dialog_closed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        if conv.checkpoint_restore_open().get_untracked() {
            conv.checkpoint_restore_open().set(false);
        }
        conv.checkpoint_restore_loading().set(false);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn confirm_restore_code_checkpoint(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        turn_id: &str,
        rewind_conversation: bool,
    ) -> Result<(), DesktopError> {
        self.close_checkpoint_restore_dialog(window_id, cx)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_task = store.shell().active_task_id().get_untracked();
        if active_task.is_empty() {
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            let task_id_owned = active_task.clone();
            let turn_id_owned = turn_id.to_owned();
            std::thread::spawn(move || {
                let res = restore_task_checkpoint_via_harness(
                    &harness,
                    &task_id_owned,
                    &turn_id_owned,
                    rewind_conversation,
                );
                dispatch_ctx.dispatch(
                    ConversationMsg::CodeCheckpointRestored {
                        task_id: task_id_owned,
                        turn_id: turn_id_owned,
                        rewind_conversation,
                        result: res,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let harness = self.harness_arc();
        let res = restore_task_checkpoint_via_harness(
            &harness,
            &active_task,
            turn_id,
            rewind_conversation,
        );
        self.handle_code_checkpoint_restored(
            window_id,
            cx,
            context,
            &active_task,
            turn_id,
            rewind_conversation,
            res,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_code_checkpoint_restored(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        task_id: &str,
        _turn_id: &str,
        rewind_conversation: bool,
        result: Result<(usize, usize), String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        match result {
            Ok((restored_count, removed_count)) => {
                let msg = if removed_count > 0 {
                    format!(
                        "已恢复代码快照（还原 {restored_count} 个文件，移除 {removed_count} 个新建文件）"
                    )
                } else {
                    format!("已恢复代码快照（还原 {restored_count} 个文件）")
                };
                self.show_toast(store, "success", msg);
                if rewind_conversation {
                    let active_project = store.shell().active_project_id().get_untracked();
                    self.sync_store_from_harness(
                        store,
                        (!active_project.is_empty()).then_some(active_project.as_str()),
                        Some(task_id),
                        None,
                    )?;
                }
                self.refresh_diff_with_ctx(window_id, cx, context)?;
                self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
            }
            Err(err) => {
                self.show_toast(store, "danger", format!("恢复代码快照失败：{err}"));
            }
        }
        self.sync_window_toast(window_id, cx)?;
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
            let (pid, tid, _, created_default) = self.create_bound_task(&current_project)?;
            if created_default {
                self.show_toast(
                    store,
                    "info",
                    "未打开本地项目，已默认关联当前目录，可随时在左下角切换项目",
                );
            }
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
                .conversation()
                .timeline_entries()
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
        self.compact_active_session_with_ctx(window_id, cx, None)
    }

    pub(super) fn compact_active_session_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_task = store.shell().active_task_id().get_untracked();
        if current_task.is_empty() {
            self.show_toast(store, "warning", "当前没有可压缩的会话");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if Self::is_task_generating(store, &current_task) {
            self.show_toast(
                store,
                "warning",
                "当前会话正在生成回复，请完成后再压缩上下文",
            );
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            self.show_toast(store, "info", "正在压缩会话上下文...");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            let harness = self.harness_arc();
            let task_id_owned = current_task.clone();
            std::thread::spawn(move || {
                let res = TaskId::new(&task_id_owned)
                    .map_err(|err| err.to_string())
                    .and_then(|parsed_task| {
                        let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                        guard
                            .compact_task_session(&parsed_task)
                            .map_err(|err| err.to_string())
                    });
                dispatch_ctx.dispatch(
                    ConversationMsg::CompactSessionCompleted {
                        task_id: task_id_owned,
                        result: res,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
        let res = self
            .harness_read()
            .compact_task_session(&parsed_task)
            .map_err(|err| err.to_string());
        self.handle_compact_session_completed(window_id, cx, &current_task, res)
    }

    pub(super) fn handle_compact_session_completed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        result: Result<ContextCompactionReport, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let active_task = store.shell().active_task_id().get_untracked();
        match result {
            Ok(report) => {
                let msg = if report.compacted {
                    format!(
                        "已压缩上下文：合并 {} 轮历史，保留最近 {} 轮",
                        report.summarized_turns, report.preserved_turns
                    )
                } else {
                    String::from("当前会话上下文较短，暂无需压缩")
                };
                if active_task == task_id {
                    self.sync_store_from_harness(
                        store,
                        (!current_project.is_empty()).then_some(current_project.as_str()),
                        Some(task_id),
                        None,
                    )?;
                }
                self.show_toast(store, "info", msg);
            }
            Err(err) => {
                self.show_toast(store, "danger", format!("压缩上下文失败：{err}"));
            }
        }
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
            let was_selected = selected.iter().any(|item| item == &key);
            selected.retain(|item| !item.starts_with(&prefix));
            if !was_selected {
                selected.push(key);
            }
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
        let active_task = store.shell().active_task_id().get_untracked();
        let Some(entry) = store
            .conversation()
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };
        let Some(turn_idx) = entry.user_turn_index else {
            return Ok(());
        };
        if store
            .conversation()
            .editing_user_turn_index()
            .get_untracked()
            .is_none()
        {
            self.pre_edit_drafts.insert(
                active_task,
                (
                    store.conversation().draft_prompt().get_untracked(),
                    store.conversation().composer_attachments().get_untracked(),
                ),
            );
        }
        store
            .conversation()
            .editing_user_turn_index()
            .set(Some(turn_idx));
        store.conversation().draft_prompt().set(entry.markdown);
        cx.flush_reactive()?;
        self.focus_composer(window_id, cx);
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
        let active_task = store.shell().active_task_id().get_untracked();
        store.conversation().editing_user_turn_index().set(None);
        let (restored_draft, restored_attachments) = self
            .pre_edit_drafts
            .remove(&active_task)
            .unwrap_or_else(|| (String::new(), Vec::new()));
        store.conversation().draft_prompt().set(restored_draft);
        store
            .conversation()
            .composer_attachments()
            .set(restored_attachments.clone());
        let ctx = self.dispatch_context_for(window_id, None);
        self.schedule_attachment_thumbnails(window_id, ctx.as_ref(), &restored_attachments);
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
        let active_task_id = session.store.shell().active_task_id().get_untracked();
        if active_task_id.is_empty() {
            return Ok(());
        }
        self.stop_task_generation(window_id, cx, &active_task_id)
    }

    pub fn stop_task_generation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !Self::is_task_generating(store, task_id) {
            return Ok(());
        }
        if let Ok(parsed) = TaskId::new(task_id) {
            let _ = self.harness_read().interrupt_task(&parsed);
        }
        let mut streams = store.conversation().live_streams().get_untracked();
        if let Some(stream) = streams.get_mut(task_id) {
            stream.status_label = String::from("正在停止...");
        }
        store.conversation().live_streams().set(streams);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn set_task_permission_mode(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        mode_key: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mode = parse_lilia_permission_mode(mode_key);
        let normalized_key = lilia_permission_mode_key(mode);
        let current_task = store.shell().active_task_id().get_untracked();
        let was_plan = store.conversation().plan_mode_enabled().get_untracked();
        if !current_task.is_empty() {
            let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
            if was_plan {
                let _ = self.harness_read().set_task_plan_mode(&parsed_task, false);
            }
            self.harness_read()
                .set_task_lilia_permission_mode(&parsed_task, mode)?;
        }
        if was_plan {
            store.conversation().plan_mode_enabled().set(false);
        }
        store
            .conversation()
            .permission_mode()
            .set(normalized_key.to_owned());
        let label = permission_mode_label_zh(normalized_key);
        self.show_toast(store, "info", format!("已切换执行模式：{label}"));
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn allow_tool_for_session_and_approve(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        resolution: ApprovalResolution,
        tool: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_task = store.shell().active_task_id().get_untracked();
        if !current_task.is_empty() && !tool.trim().is_empty() {
            let parsed_task = TaskId::new(&current_task).map_err(HarnessError::from)?;
            self.harness_read()
                .allow_tool_for_session(&parsed_task, tool)?;
            self.show_toast(store, "success", format!("本会话将自动允许工具 `{tool}`"));
            self.sync_window_toast(window_id, cx)?;
        }
        match context {
            Some(ctx) => self.start_async_approval(window_id, cx, ctx, resolution),
            None => self.resolve_approval(window_id, cx, resolution),
        }
    }

    pub(super) fn allow_tool_durably_and_approve(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        resolution: ApprovalResolution,
        tool: &str,
        pattern: Option<&str>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !tool.trim().is_empty() {
            let trimmed_tool = tool.trim().to_owned();
            let approval_summary = store
                .conversation()
                .approvals()
                .get_untracked()
                .into_iter()
                .find(|item| item.action_id == resolution.action_id)
                .map(|item| item.summary)
                .unwrap_or_default();
            let (command_prefix, path_glob) =
                extract_approval_rule_scope(&trimmed_tool, &approval_summary, pattern);
            let scope_tag = command_prefix
                .as_deref()
                .or(path_glob.as_deref())
                .unwrap_or("all");
            let slug: String = scope_tag
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .take(36)
                .collect();
            let rule_id = format!("allow-{trimmed_tool}-{slug}");
            let rule = PermissionRule {
                id: rule_id,
                tool: trimmed_tool.clone(),
                command_prefix: command_prefix.clone(),
                path_glob: path_glob.clone(),
                action: PermissionRuleAction::Allow,
                enabled: true,
            };
            self.harness_read().upsert_permission_rule(rule)?;
            let scope_desc = command_prefix
                .or(path_glob)
                .map(|s| format!("（范围：{s}）"))
                .unwrap_or_default();
            self.show_toast(
                store,
                "success",
                format!("已添加永久允许规则：`{trimmed_tool}`{scope_desc}"),
            );
            self.sync_window_toast(window_id, cx)?;
        }
        match context {
            Some(ctx) => self.start_async_approval(window_id, cx, ctx, resolution),
            None => self.resolve_approval(window_id, cx, resolution),
        }
    }

    pub(super) fn add_durable_permission_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        tool: &str,
        pattern: Option<&str>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed_tool = tool.trim();
        if trimmed_tool.is_empty() {
            return Ok(());
        }
        let clean_pattern = pattern
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let rule = PermissionRule {
            id: match &clean_pattern {
                Some(pat) => format!("allow-{trimmed_tool}-{pat}"),
                None => format!("allow-{trimmed_tool}"),
            },
            tool: trimmed_tool.to_owned(),
            command_prefix: clean_pattern,
            path_glob: None,
            action: PermissionRuleAction::Allow,
            enabled: true,
        };
        self.harness_read().upsert_permission_rule(rule)?;
        self.show_toast(
            store,
            "success",
            format!("已添加永久规则：`{trimmed_tool}`"),
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn remove_durable_permission_rule(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rule_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        self.harness_read().remove_permission_rule(rule_id)?;
        self.show_toast(store, "info", "已移除权限规则");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn approve_all_pending(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            return Ok(());
        }
        if Self::is_task_generating(store, &task_id) {
            self.show_toast(store, "warning", "当前会话正在生成回复，请等待完成后再审批");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let approvals = store.conversation().approvals().get_untracked();
        if approvals.is_empty() {
            return Ok(());
        }
        let turn_id = approvals[0].turn_id.clone();
        let decisions: Vec<PermissionDecision> = approvals
            .iter()
            .filter(|a| a.turn_id == turn_id)
            .map(|a| PermissionDecision {
                session_id: a.session_id.clone(),
                turn_id: a.turn_id.clone(),
                action_id: a.action_id.clone(),
                version: a.version,
                decision: PermissionDecisionKind::Approved,
            })
            .collect();
        let approved_ids: std::collections::HashSet<String> =
            decisions.iter().map(|d| d.action_id.clone()).collect();
        let mut remaining = approvals;
        remaining.retain(|a| !approved_ids.contains(&a.action_id));
        let remaining_len = remaining.len();
        store.conversation().approvals().set(remaining);
        store
            .conversation()
            .pending_approval_count()
            .set(remaining_len);
        if let Some(ctx) = context {
            self.spawn_turn_worker(
                window_id,
                cx,
                ctx,
                task_id,
                "已全部批准，正在继续执行...",
                move |exec, tid| exec.submit_task_approval(tid, &turn_id, decisions),
            )
        } else {
            let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
            self.harness_read()
                .submit_task_approval(&parsed_task, &turn_id, decisions)?;
            let current_project = store.shell().active_project_id().get_untracked();
            self.sync_store_from_harness(
                store,
                (!current_project.is_empty()).then_some(current_project.as_str()),
                Some(&task_id),
                None,
            )?;
            cx.flush_reactive()?;
            Ok(())
        }
    }

    pub fn resolve_approval(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        resolution: ApprovalResolution,
    ) -> Result<(), DesktopError> {
        self.resolve_approval_with_reason(window_id, cx, resolution, None)
    }

    pub fn resolve_approval_with_reason(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        resolution: ApprovalResolution,
        reason: Option<String>,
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
        let action_id_key = resolution.action_id.clone();
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id.clone(),
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        let mut reasons_map = HashMap::new();
        if !resolution.approved
            && let Some(r) = reason.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            reasons_map.insert(action_id_key.clone(), r.to_owned());
        }
        let mut stored_reasons = store
            .conversation()
            .approval_rejection_reasons()
            .get_untracked();
        if stored_reasons.remove(&action_id_key).is_some() {
            store
                .conversation()
                .approval_rejection_reasons()
                .set(stored_reasons);
        }
        let result = self.harness_read().submit_task_approval_with_reasons(
            &parsed_task,
            &resolution.turn_id,
            vec![decision],
            reasons_map,
        )?;
        self.sync_store_from_harness(
            store,
            (!current_project.is_empty()).then_some(current_project.as_str()),
            Some(&current_task),
            None,
        )?;
        if !resolution.approved {
            let toast_msg = match result.status {
                lilia_harness::AgentRunStatus::Cancelled => "已停止生成",
                _ => "已拒绝本次调用，代理将继续调整方案",
            };
            self.show_toast(store, "info", toast_msg);
            self.sync_window_toast(window_id, cx)?;
        }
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
    pub(super) fn spawn_turn_worker_with_prepare<T, P, R>(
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
        if Self::is_task_generating(store, &task_id) {
            return Ok(());
        }

        let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
        let mut gen_ids = store.conversation().generating_task_ids().get_untracked();
        if !gen_ids.iter().any(|id| id == &task_id) {
            gen_ids.push(task_id.clone());
            store.conversation().generating_task_ids().set(gen_ids);
        }
        let running_count = store
            .conversation()
            .generating_task_ids()
            .get_untracked()
            .len();
        self.sync_tray_running_count(running_count);
        let mut streams = store.conversation().live_streams().get_untracked();
        let mut stream_state = LiveTaskStreamState::empty(task_id.clone());
        stream_state.status_label = initial_status.to_owned();
        streams.insert(task_id.clone(), stream_state);
        store.conversation().live_streams().set(streams);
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
        let elicit_harness = self.harness_arc();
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
                            completed_cleanly: false,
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
            let task_stream = turn_executor.subscribe_task_stream(&parsed_task).ok();
            let session_tracker = task_stream.as_ref().map(|stream| stream.tracker.clone());
            if let Some(stream) = task_stream {
                let TaskStreamHandle {
                    mut durable, live, ..
                } = stream;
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
                                            task_id: durable_task_id.clone(),
                                            call_id,
                                            tool_name: name.clone(),
                                            summary,
                                        }
                                        .into(),
                                    );
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamStatusNote {
                                            task_id: durable_task_id.clone(),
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
                                            task_id: durable_task_id.clone(),
                                            call_id,
                                            ok,
                                            detail: summary,
                                        }
                                        .into(),
                                    );
                                    durable_ctx.dispatch(
                                        ConversationMsg::StreamStatusNote {
                                            task_id: durable_task_id.clone(),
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
                                            task_id: durable_task_id.clone(),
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
                                            task_id: durable_task_id.clone(),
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
                        while let Some(up) = rx.try_recv() {
                            let matches = subagent_tracker
                                .as_ref()
                                .map(|t| t.matches_session(Some(&up.parent_session_id)))
                                .unwrap_or(true);
                            if matches && !up.node.summary.trim().is_empty() {
                                durable_ctx.dispatch(
                                    ConversationMsg::StreamStatusNote {
                                        task_id: durable_task_id.clone(),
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
                    completed_cleanly: matches!(
                        run.status,
                        lilia_harness::AgentRunStatus::Completed
                    ),
                }
                .into(),
                Err(err) if err.is_cancelled() => ConversationMsg::TurnFinished {
                    task_id,
                    status_note: Some(String::from("已停止生成")),
                    error: None,
                    cancelled: true,
                    completed_cleanly: false,
                }
                .into(),
                Err(err) => ConversationMsg::TurnFinished {
                    task_id,
                    status_note: None,
                    error: Some(err.to_string()),
                    cancelled: false,
                    completed_cleanly: false,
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
        let active_task = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &active_task) {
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
        {
            if self.execute_slash_command(window_id, cx, Some(context), &trimmed_raw)? {
                return Ok(());
            }
            let skills = store.conversation().discovered_skills().get_untracked();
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

        let workspace_root = self.active_workspace_root(store)?;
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

        let current_project = store.shell().active_project_id().get_untracked();
        let current_task = store.shell().active_task_id().get_untracked();
        let selected_perm_mode = store.conversation().permission_mode().get_untracked();
        let (project_id, task_id) = if current_task.is_empty() {
            let (pid, tid, _, _) = self.create_bound_task(&current_project)?;
            if let Ok(parsed_new_task) = TaskId::new(&tid) {
                let _ = self.harness_read().set_task_lilia_permission_mode(
                    &parsed_new_task,
                    parse_lilia_permission_mode(&selected_perm_mode),
                );
            }
            (pid, tid)
        } else {
            (current_project, current_task)
        };

        let editing_turn = if override_prompt.is_some() {
            store.conversation().editing_user_turn_index().set(None);
            self.pre_edit_drafts.remove(&task_id);
            None
        } else {
            store
                .conversation()
                .editing_user_turn_index()
                .get_untracked()
        };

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
        let saved_for_recovery =
            clear_draft.then(|| (task_id.clone(), raw_prompt.clone(), attachments.clone()));
        if clear_draft {
            if !trimmed_raw.is_empty() {
                self.record_prompt_history(&trimmed_raw);
            }
            store.conversation().draft_prompt().set(String::new());
            store.conversation().composer_attachments().set(Vec::new());
            store
                .conversation()
                .composer_attachment_slots()
                .set(BTreeMap::new());
            store.conversation().editing_user_turn_index().set(None);
            self.pre_edit_drafts.remove(&task_id);
            self.task_drafts.remove(&task_id);
            self.persist_drafts_sync();
        }
        self.sync_active_task_projection(
            store,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&task_id),
        )?;
        self.sync_breadcrumb(window_id, cx)?;

        let parts = attachments_to_content_parts(&attachments);
        let spawn_result = if let Some(user_turn_index) = editing_turn {
            self.spawn_turn_worker_with_prepare(
                window_id,
                cx,
                context,
                task_id,
                "正在重新生成...",
                move |exec, tid| {
                    let expanded_raw = expand_prompt_mentions_with_mcp(
                        &trimmed_raw,
                        workspace_root.as_deref(),
                        |server, uri| {
                            exec.read_mcp_resource(server, uri)
                                .map(|val| format_mcp_resource_value(&val))
                                .map_err(|e| e.to_string())
                        },
                    );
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
                    let expanded_raw = expand_prompt_mentions_with_mcp(
                        &trimmed_raw,
                        workspace_root.as_deref(),
                        |server, uri| {
                            exec.read_mcp_resource(server, uri)
                                .map(|val| format_mcp_resource_value(&val))
                                .map_err(|e| e.to_string())
                        },
                    );
                    let effective_prompt =
                        format_prompt_with_attachments(&expanded_raw, &attachments);
                    exec.run_task_prompt_with_parts(tid, &effective_prompt, parts)
                },
            )
        };
        if spawn_result.is_err() {
            if let Some((_, prev_prompt, prev_attachments)) = saved_for_recovery {
                store.conversation().draft_prompt().set(prev_prompt);
                store
                    .conversation()
                    .composer_attachments()
                    .set(prev_attachments);
                let _ = cx.flush_reactive();
            }
        } else {
            self.last_submitted_draft = saved_for_recovery;
        }
        spawn_result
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
        let task_id = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &task_id) {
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
        let task_id = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &task_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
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
        let all_answered = !answers.is_empty()
            && answers
                .iter()
                .all(|ans| !ans.selected_options.is_empty() || ans.free_text.is_some());
        if !all_answered {
            self.show_toast(store, "warning", "请先回答所有必填问题后再提交");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let turn_id = req.turn_id.clone();
        let resolution = build_ask_user_resolution(&req, answers);
        let mut next_free_texts = free_texts;
        let prefix = format!("{interaction_id}::");
        next_free_texts.retain(|k, _| !k.starts_with(&prefix));
        store
            .conversation()
            .ask_user_free_texts()
            .set(next_free_texts);
        store.conversation().ask_user_selected().set(Vec::new());
        let mut remaining_asks = store.conversation().pending_ask_users().get_untracked();
        remaining_asks.retain(|item| item.interaction_id != interaction_id);
        store.conversation().pending_ask_users().set(remaining_asks);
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
        let task_id = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &task_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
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
        let mut feedbacks = store
            .conversation()
            .plan_revision_feedbacks()
            .get_untracked();
        let note_raw = feedbacks.remove(interaction_id).unwrap_or_default();
        let note = (!note_raw.trim().is_empty()).then(|| note_raw.trim().to_owned());
        let turn_id = req.turn_id.clone();
        let resolution = approve_plan_resolution(&req, note);
        store
            .conversation()
            .plan_revision_feedbacks()
            .set(feedbacks);
        let mut remaining_plans = store.conversation().pending_plan_reviews().get_untracked();
        remaining_plans.retain(|item| item.interaction_id != interaction_id);
        store
            .conversation()
            .pending_plan_reviews()
            .set(remaining_plans);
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
        let task_id = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &task_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let mut feedbacks = store
            .conversation()
            .plan_revision_feedbacks()
            .get_untracked();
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
        store
            .conversation()
            .plan_revision_feedbacks()
            .set(feedbacks);
        let mut remaining_plans = store.conversation().pending_plan_reviews().get_untracked();
        remaining_plans.retain(|item| item.interaction_id != interaction_id);
        store
            .conversation()
            .pending_plan_reviews()
            .set(remaining_plans);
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
        let task_id = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &task_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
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
        store
            .conversation()
            .ask_user_free_texts()
            .set(next_free_texts);
        store.conversation().ask_user_selected().set(Vec::new());
        let mut feedbacks = store
            .conversation()
            .plan_revision_feedbacks()
            .get_untracked();
        feedbacks.remove(interaction_id);
        store
            .conversation()
            .plan_revision_feedbacks()
            .set(feedbacks);
        let mut remaining_asks = store.conversation().pending_ask_users().get_untracked();
        remaining_asks.retain(|item| item.interaction_id != interaction_id);
        store.conversation().pending_ask_users().set(remaining_asks);
        let mut remaining_plans = store.conversation().pending_plan_reviews().get_untracked();
        remaining_plans.retain(|item| item.interaction_id != interaction_id);
        store
            .conversation()
            .pending_plan_reviews()
            .set(remaining_plans);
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
        let task_id = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &task_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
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
        let resolved_action_id = resolution.action_id.clone();
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id,
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        let mut remaining_approvals = store.conversation().approvals().get_untracked();
        remaining_approvals.retain(|item| item.action_id != resolved_action_id);
        let remaining_count = remaining_approvals.len();
        store.conversation().approvals().set(remaining_approvals);
        store
            .conversation()
            .pending_approval_count()
            .set(remaining_count);
        let initial_status = if resolution.approved {
            "正在继续执行..."
        } else {
            self.show_toast(store, "info", "已拒绝本次调用，代理将继续调整方案");
            self.sync_window_toast(window_id, cx)?;
            "已拒绝本次调用，代理将继续调整方案..."
        };
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            initial_status,
            move |exec, tid| exec.submit_task_approval(tid, &turn_id, vec![decision]),
        )
    }

    pub(super) fn start_async_approval_with_reason(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        resolution: ApprovalResolution,
        reason: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let task_id = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &task_id) {
            let msg = "当前会话正在生成回复，请等待完成或先点击停止";
            self.show_toast(store, "warning", msg);
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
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
        let resolved_action_id = resolution.action_id.clone();
        let decision = PermissionDecision {
            session_id: resolution.session_id,
            turn_id: resolution.turn_id,
            action_id: resolution.action_id,
            version: resolution.version,
            decision: kind,
        };
        let mut reasons_map = HashMap::new();
        if !resolution.approved
            && let Some(r) = reason.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            reasons_map.insert(resolved_action_id.clone(), r.to_owned());
        }
        let mut stored_reasons = store
            .conversation()
            .approval_rejection_reasons()
            .get_untracked();
        if stored_reasons.remove(&resolved_action_id).is_some() {
            store
                .conversation()
                .approval_rejection_reasons()
                .set(stored_reasons);
        }
        let mut remaining_approvals = store.conversation().approvals().get_untracked();
        remaining_approvals.retain(|item| item.action_id != resolved_action_id);
        let remaining_count = remaining_approvals.len();
        store.conversation().approvals().set(remaining_approvals);
        store
            .conversation()
            .pending_approval_count()
            .set(remaining_count);
        let initial_status = if resolution.approved {
            "正在继续执行..."
        } else {
            self.show_toast(store, "info", "已拒绝本次调用，代理将继续调整方案");
            self.sync_window_toast(window_id, cx)?;
            "已拒绝本次调用，代理将继续调整方案..."
        };
        self.spawn_turn_worker(
            window_id,
            cx,
            context,
            task_id,
            initial_status,
            move |exec, tid| {
                exec.submit_task_approval_with_reasons(tid, &turn_id, vec![decision], reasons_map)
            },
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

    pub(crate) fn handle_stream_reasoning_delta(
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
        if !Self::is_task_generating(store, task_id) {
            return Ok(());
        }
        self.pending_stream_deltas
            .entry(task_id.to_owned())
            .or_default()
            .reasoning
            .push_str(delta);
        self.publish_desktop_remote_event(
            "turn.event",
            task_id,
            serde_json::json!({ "kind": "reasoning.delta", "text": delta }),
        );
        self.maybe_flush_stream_deltas(window_id, cx, false)
    }

    pub(crate) fn handle_stream_text_delta(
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
        if !Self::is_task_generating(store, task_id) {
            return Ok(());
        }
        self.pending_stream_deltas
            .entry(task_id.to_owned())
            .or_default()
            .reply
            .push_str(delta);
        self.publish_desktop_remote_event(
            "turn.event",
            task_id,
            serde_json::json!({ "kind": "message.delta", "text": delta }),
        );
        self.maybe_flush_stream_deltas(window_id, cx, false)
    }

    pub(super) fn handle_stream_status_note(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        note: &str,
    ) -> Result<(), DesktopError> {
        self.flush_pending_stream_deltas(window_id, cx)?;
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !Self::is_task_generating(store, task_id) {
            return Ok(());
        }
        let mut streams = store.conversation().live_streams().get_untracked();
        let entry = streams
            .entry(task_id.to_owned())
            .or_insert_with(|| LiveTaskStreamState::empty(task_id.to_owned()));
        entry.status_label = note.to_owned();
        store.conversation().live_streams().set(streams);
        let _ = self.sync_subagents_and_domain(store, task_id);
        self.publish_desktop_remote_event(
            "turn.event",
            task_id,
            serde_json::json!({ "kind": "status", "note": note }),
        );
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn handle_stream_tool_call_started(
        &mut self,
        window_id: WindowId,
        task_id: &str,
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
        if !Self::is_task_generating(store, task_id) {
            return Ok(());
        }
        let mut streams = store.conversation().live_streams().get_untracked();
        let entry = streams
            .entry(task_id.to_owned())
            .or_insert_with(|| LiveTaskStreamState::empty(task_id.to_owned()));
        if let Some(existing) = entry
            .live_tools
            .iter_mut()
            .find(|item| item.call_id == call_id)
        {
            existing.tool_name = tool_name.to_owned();
            existing.summary = summary.to_owned();
            existing.status = String::from("running");
        } else {
            entry.live_tools.push(LiveToolCallRow {
                call_id: call_id.to_owned(),
                tool_name: tool_name.to_owned(),
                summary: summary.to_owned(),
                status: String::from("running"),
                detail: String::new(),
            });
        }
        store.conversation().live_streams().set(streams);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn handle_stream_tool_call_finished(
        &mut self,
        window_id: WindowId,
        task_id: &str,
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
        let mut streams = store.conversation().live_streams().get_untracked();
        if let Some(entry) = streams.get_mut(task_id) {
            let status = if ok { "done" } else { "failed" };
            if let Some(existing) = entry
                .live_tools
                .iter_mut()
                .find(|item| item.call_id == call_id)
            {
                existing.status = String::from(status);
                existing.detail = detail.to_owned();
            }
            store.conversation().live_streams().set(streams);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_turn_finished(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        task_id: &str,
        status_note: Option<String>,
        error: Option<String>,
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
        let active_task = store.shell().active_task_id().get_untracked();
        let is_background_task = !active_task.is_empty() && active_task != task_id;
        let (had_streamed_reply, had_live_content) = store
            .conversation()
            .live_streams()
            .get_untracked()
            .get(task_id)
            .map(|s| {
                (
                    !s.reply_text.trim().is_empty(),
                    !s.reply_text.trim().is_empty() || !s.live_tools.is_empty(),
                )
            })
            .unwrap_or((false, false));

        if error.is_some()
            && !had_streamed_reply
            && !is_background_task
            && let Some((submitted_task, prev_prompt, prev_attachments)) =
                self.last_submitted_draft.take()
        {
            if submitted_task == task_id
                && store
                    .conversation()
                    .draft_prompt()
                    .get_untracked()
                    .trim()
                    .is_empty()
                && store
                    .conversation()
                    .composer_attachments()
                    .get_untracked()
                    .is_empty()
            {
                store.conversation().draft_prompt().set(prev_prompt);
                store
                    .conversation()
                    .composer_attachments()
                    .set(prev_attachments);
            }
        } else if self
            .last_submitted_draft
            .as_ref()
            .is_some_and(|(submitted_task, _, _)| submitted_task == task_id)
        {
            self.last_submitted_draft = None;
        }

        let mut gen_ids = store.conversation().generating_task_ids().get_untracked();
        gen_ids.retain(|id| id != task_id);
        let running_count = gen_ids.len();
        let any_still_generating = !gen_ids.is_empty();
        store.conversation().generating_task_ids().set(gen_ids);
        self.sync_tray_running_count(running_count);

        if is_background_task && !cancelled {
            let mut unread = store.conversation().unread_task_ids().get_untracked();
            if !unread.iter().any(|id| id == task_id) {
                unread.push(task_id.to_owned());
                store.conversation().unread_task_ids().set(unread);
            }
        }

        if !is_background_task || !any_still_generating {
            store.tools().agent_terminal_running().set(false);
            store.tools().live_terminal_stdout().set(String::new());
            store.tools().live_terminal_stderr().set(String::new());
            store.tools().live_terminal_elapsed_ms().set(0);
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

        let sync_task = if active_task.is_empty() {
            task_id
        } else {
            active_task.as_str()
        };
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
            let mut streams = store.conversation().live_streams().get_untracked();
            if !is_background_task && had_live_content && error.is_none() {
                if let Some(entry) = streams.get_mut(task_id) {
                    entry.handing_off = true;
                    entry.status_label.clear();
                }
            } else {
                streams.remove(task_id);
            }
            store.conversation().live_streams().set(streams);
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
                store,
                (!active_project.is_empty()).then_some(active_project.as_str()),
                Some(sync_task),
                None,
            )?;
            let mut streams = store.conversation().live_streams().get_untracked();
            streams.remove(task_id);
            store.conversation().live_streams().set(streams);
            if let Ok(stats) = self.harness_read().global_usage_stats() {
                let overview = crate::store::GlobalUsageOverview::from_harness(&stats);
                if store.conversation().global_usage().get_untracked() != overview {
                    store.conversation().global_usage().set(overview);
                }
            }
        }

        let task_title = store
            .shell()
            .tasks()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == task_id)
            .map(|t| t.title)
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| task_id.to_owned());

        if (!self.window_focused || self.window_hidden) && !cancelled {
            let notification = if let Some(err_msg) = error.as_deref() {
                Some((
                    "LiliaCode · 任务失败",
                    format!("「{task_title}」执行失败：{err_msg}"),
                ))
            } else if status_note.as_deref() == Some("等待工具审批") {
                Some((
                    "LiliaCode · 需要工具审批",
                    format!("「{task_title}」等待你的审批"),
                ))
            } else if status_note.as_deref() == Some("等待用户交互") {
                Some((
                    "LiliaCode · 等待你的回复",
                    format!("「{task_title}」等待你的确认"),
                ))
            } else if completed_cleanly {
                Some((
                    "LiliaCode · 任务已完成",
                    format!("「{task_title}」已完成回复"),
                ))
            } else {
                None
            };
            if let Some((title, body)) = notification {
                let _ =
                    lilia_platform::send_desktop_notification_with_tag(title, &body, Some(task_id));
            }
        }
        self.refresh_global_pending_interactions(window_id, None);

        if is_background_task {
            if cancelled {
                self.show_toast(store, "info", format!("后台会话「{task_title}」已停止生成"));
            } else if let Some(err_msg) = error {
                self.show_toast(
                    store,
                    "danger",
                    format!("后台会话「{task_title}」执行失败：{err_msg}"),
                );
            } else if status_note.as_deref() == Some("等待工具审批") {
                self.show_toast(
                    store,
                    "warning",
                    format!("后台会话「{task_title}」需要工具审批"),
                );
            } else if status_note.as_deref() == Some("等待用户交互") {
                self.show_toast(
                    store,
                    "warning",
                    format!("后台会话「{task_title}」等待你的确认或回复"),
                );
            } else {
                self.show_toast(
                    store,
                    "success",
                    format!("后台会话「{task_title}」已完成回复"),
                );
            }
        } else if cancelled {
            self.show_toast(store, "info", "已停止生成");
        } else if let Some(err_msg) = error {
            self.show_toast(store, "danger", err_msg);
        }

        let steered = self.steer_queued_task_ids.remove(task_id);
        let has_queued = self
            .queued_prompts
            .get(task_id)
            .is_some_and(|queue| !queue.is_empty());
        if ((completed_cleanly && !cancelled) || steered) && !has_error && has_queued {
            let has_blocking_for_task = if let Ok(parsed_task) = TaskId::new(task_id) {
                let guard = self.harness_read();
                let pending_interactions = guard
                    .task_pending_interactions(&parsed_task)
                    .map(|list| !list.is_empty())
                    .unwrap_or(false);
                let pending_approvals = guard
                    .task_trajectory(&parsed_task)
                    .map(|view| view.pending_approval_count() > 0)
                    .unwrap_or(false);
                pending_interactions || pending_approvals
            } else {
                false
            };
            if !has_blocking_for_task && self.harness_read().has_registered_provider() {
                let next_item = self
                    .queued_prompts
                    .get_mut(task_id)
                    .and_then(|queue| (!queue.is_empty()).then(|| queue.remove(0)));
                if self.queued_prompts.get(task_id).is_some_and(Vec::is_empty) {
                    self.queued_prompts.remove(task_id);
                }
                if let Some(item) = next_item {
                    self.persist_drafts_sync();
                    if !is_background_task {
                        self.sync_active_queued_prompts_to_store(store, &active_task);
                    }
                    if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
                        let _ = self.dispatch_queued_prompt_async(
                            window_id,
                            cx,
                            &dispatch_ctx,
                            task_id,
                            item,
                        );
                    } else {
                        let _ = self.dispatch_queued_prompt_sync(window_id, cx, task_id, item);
                    }
                }
            }
        } else if completed_cleanly
            && !cancelled
            && !has_error
            && !self.pending_cli_prompts.is_empty()
            && self.harness_read().has_registered_provider()
            && let Some(next_cli) = self.pending_cli_prompts.front().cloned()
        {
            if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, None) {
                dispatch_ctx.dispatch(ShellMsg::ApplyPendingCliPrompt(next_cli).into());
            } else {
                let _ = self.apply_pending_cli_prompt(window_id, cx, None, &next_cli);
            }
        }
        self.sync_breadcrumb(window_id, cx)?;
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn set_task_model_override(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        provider_id: Option<String>,
        model: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let task_id = store.shell().active_task_id().get_untracked();
        let cleaned_provider = provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let cleaned_model = model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Ok(parsed_task) = TaskId::new(&task_id) {
            let override_res = {
                let guard = self.harness_read();
                guard
                    .set_task_provider_override(&parsed_task, cleaned_provider.as_deref())
                    .and_then(|_| {
                        guard.set_task_model_override(&parsed_task, cleaned_model.as_deref())
                    })
            };
            if let Err(err) = override_res {
                self.show_toast(store, "danger", err.to_string());
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
        } else if let Some(pid) = cleaned_provider.as_deref() {
            let res = self.harness_read().set_default_provider_profile(pid);
            if let Err(err) = res {
                self.show_toast(store, "danger", err.to_string());
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
        }
        store
            .conversation()
            .task_provider_override()
            .set(cleaned_provider);
        store
            .conversation()
            .task_model_override()
            .set(cleaned_model.clone());
        let active_project = store.shell().active_project_id().get_untracked();
        self.sync_store_from_harness(
            store,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            (!task_id.is_empty()).then_some(task_id.as_str()),
            None,
        )?;
        let label = cleaned_model.unwrap_or_else(|| String::from("全局默认模型"));
        self.show_toast(store, "info", format!("当前会话模型已切换为 {label}"));
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn set_task_reasoning_effort(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        effort_key: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let effort = match effort_key.trim().to_ascii_lowercase().as_str() {
            "low" => ReasoningEffort::Low,
            "medium" => ReasoningEffort::Medium,
            "high" => ReasoningEffort::High,
            _ => ReasoningEffort::Auto,
        };
        let normalized = match effort {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Auto => "auto",
        };
        let task_id = store.shell().active_task_id().get_untracked();
        if let Ok(parsed_task) = TaskId::new(&task_id) {
            self.harness_read()
                .set_task_reasoning_effort(&parsed_task, effort)?;
        }
        store
            .conversation()
            .task_reasoning_effort()
            .set(normalized.to_owned());
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn copy_markdown_code(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        code: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if let Err(err) = crate::clipboard::write_text(code) {
            self.show_toast(store, "warning", format!("复制代码失败：{err:?}"));
        } else {
            self.show_toast(store, "success", "已复制代码到剪贴板");
        }
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn open_conversation_search(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conv = store.conversation();
        conv.search_open().set(true);
        let query = conv.search_query().get_untracked();
        let entries = conv.timeline_entries().get_untracked();
        let matches = search_matches_for_entries(&entries, &query);
        conv.search_match_ids().set(matches);
        conv.search_active_index().set(0);
        cx.flush_reactive()?;
        if let Some(session) = self.windows.get(&window_id)
            && let Some(composer_node) = session
                .targets
                .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
        {
            let doc = session.document;
            let _ = cx.focus_node(doc, composer_node);
        }
        Ok(())
    }

    pub(super) fn close_conversation_search(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        conv.search_open().set(false);
        conv.search_match_ids().set(Vec::new());
        conv.search_active_index().set(0);
        cx.flush_reactive()?;
        if let Some(session) = self.windows.get(&window_id)
            && let Some(composer_node) = session
                .targets
                .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
        {
            let doc = session.document;
            let _ = cx.focus_node(doc, composer_node);
        }
        Ok(())
    }

    pub(super) fn set_conversation_search_query(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        query: String,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        let entries = conv.timeline_entries().get_untracked();
        let matches = search_matches_for_entries(&entries, &query);
        conv.search_query().set(query);
        conv.search_match_ids().set(matches);
        conv.search_active_index().set(0);
        cx.flush_reactive()?;
        if let Some(session) = self.windows.get(&window_id)
            && let Some(composer_node) = session
                .targets
                .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
        {
            let doc = session.document;
            let _ = cx.focus_node(doc, composer_node);
        }
        Ok(())
    }

    pub(super) fn step_conversation_search_match(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        delta: isize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        let count = conv.search_match_ids().get_untracked().len();
        if count == 0 {
            return Ok(());
        }
        let current = conv.search_active_index().get_untracked() % count;
        let next = ((current as isize + delta).rem_euclid(count as isize)) as usize;
        conv.search_active_index().set(next);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn schedule_attachment_thumbnails(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        rows: &[crate::store::ComposerAttachmentRow],
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        let mut slots = store
            .conversation()
            .composer_attachment_slots()
            .get_untracked();
        let mut to_decode = Vec::new();
        for row in rows {
            if !row.is_image || row.stored_path.trim().is_empty() {
                continue;
            }
            let cache_key = format!("att::{}", row.stored_path);
            if let Some(entry) = self.uploaded_image_slots.get(&cache_key) {
                slots.insert(row.stored_path.clone(), entry.clone());
                continue;
            }
            if !self.pending_image_decodes.contains(&cache_key) {
                self.pending_image_decodes.insert(cache_key);
                to_decode.push(row.stored_path.clone());
            }
        }
        store.conversation().composer_attachment_slots().set(slots);
        if to_decode.is_empty() {
            return;
        }
        let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) else {
            for path in to_decode {
                self.pending_image_decodes.remove(&format!("att::{path}"));
            }
            return;
        };
        std::thread::spawn(move || {
            let mut decoded = Vec::new();
            for path in to_decode {
                if let Ok(bytes) = std::fs::read(&path)
                    && let Ok((w, h, rgba)) = decode_image_thumbnail_rgba8(&bytes, 240)
                {
                    decoded.push((path, w, h, rgba));
                } else {
                    decoded.push((path, 0, 0, Vec::new()));
                }
            }
            dispatch_ctx.dispatch(ConversationMsg::AttachmentThumbnailsDecoded(decoded).into());
        });
    }

    pub(super) fn handle_attachment_thumbnails_decoded(
        &mut self,
        _window_id: WindowId,
        cx: &mut AppContext,
        items: Vec<(String, u32, u32, Vec<u8>)>,
    ) -> Result<(), DesktopError> {
        let mut updated = Vec::new();
        for (path, width, height, rgba) in items {
            let cache_key = format!("att::{path}");
            self.pending_image_decodes.remove(&cache_key);
            if width == 0 || height == 0 || rgba.is_empty() {
                continue;
            }
            let seq = self
                .next_markdown_texture_seq
                .fetch_add(1, Ordering::Relaxed);
            let slot = format!("attachment-thumb-{seq}");
            let _ = self.upload_rgba8_to_all_windows(&slot, width, height, &rgba);
            let entry = (slot, width, height);
            self.uploaded_image_slots.insert(cache_key, entry.clone());
            updated.push((path, entry));
        }
        if !updated.is_empty() {
            for session in self.windows.values() {
                let store = session.store;
                let attachments = store.conversation().composer_attachments().get_untracked();
                let mut slots = store
                    .conversation()
                    .composer_attachment_slots()
                    .get_untracked();
                let mut changed = false;
                for (path, entry) in &updated {
                    if attachments.iter().any(|a| &a.stored_path == path)
                        && slots.get(path) != Some(entry)
                    {
                        slots.insert(path.clone(), entry.clone());
                        changed = true;
                    }
                }
                if changed {
                    store.conversation().composer_attachment_slots().set(slots);
                }
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(super) fn schedule_inline_markdown_images(
        &mut self,
        window_id: WindowId,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        markdown_texts: &[String],
    ) {
        let Some(session) = self.windows.get(&window_id) else {
            return;
        };
        let store = session.store;
        let mut resolved_map = store
            .conversation()
            .inline_markdown_images()
            .get_untracked();
        let mut seen_sources = std::collections::HashSet::new();
        let mut jobs: Vec<(String, std::path::PathBuf)> = Vec::new();

        for text in markdown_texts {
            if !text.contains("![") {
                continue;
            }
            let md = NativeMarkdown::parse(text);
            for img in md.images() {
                let src = img.source.trim().to_owned();
                if src.is_empty() || !seen_sources.insert(src.clone()) {
                    continue;
                }
                let lower = src.to_ascii_lowercase();
                if lower.starts_with("http://")
                    || lower.starts_with("https://")
                    || lower.starts_with("data:")
                {
                    continue;
                }
                let cache_key = format!("md::{src}");
                if let Some(entry) = self.uploaded_image_slots.get(&cache_key) {
                    resolved_map.entry(src).or_insert_with(|| entry.clone());
                    continue;
                }
                if self.pending_image_decodes.contains(&cache_key) {
                    continue;
                }
                if let Some(path) = self.resolve_local_image_path(store, &src) {
                    self.pending_image_decodes.insert(cache_key);
                    jobs.push((src, path));
                }
            }
        }
        store
            .conversation()
            .inline_markdown_images()
            .set(resolved_map);
        if jobs.is_empty() {
            return;
        }
        let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) else {
            for (src, _) in jobs {
                self.pending_image_decodes.remove(&format!("md::{src}"));
            }
            return;
        };
        std::thread::spawn(move || {
            let mut decoded = Vec::new();
            for (src, path) in jobs {
                if let Ok(bytes) = std::fs::read(&path)
                    && let Ok((w, h, rgba)) = decode_image_rgba8_bytes(&bytes)
                {
                    decoded.push((src, w, h, rgba));
                } else {
                    decoded.push((src, 0, 0, Vec::new()));
                }
            }
            dispatch_ctx.dispatch(ConversationMsg::InlineImagesDecoded(decoded).into());
        });
    }

    pub(super) fn handle_inline_images_decoded(
        &mut self,
        _window_id: WindowId,
        cx: &mut AppContext,
        items: Vec<(String, u32, u32, Vec<u8>)>,
    ) -> Result<(), DesktopError> {
        let mut updated = Vec::new();
        for (source, width, height, rgba) in items {
            let cache_key = format!("md::{source}");
            self.pending_image_decodes.remove(&cache_key);
            if width == 0 || height == 0 || rgba.is_empty() {
                continue;
            }
            let seq = self
                .next_markdown_texture_seq
                .fetch_add(1, Ordering::Relaxed);
            let slot = format!("inline-md-image-{seq}");
            let _ = self.upload_rgba8_to_all_windows(&slot, width, height, &rgba);
            let entry = (slot, width, height);
            self.uploaded_image_slots.insert(cache_key, entry.clone());
            updated.push((source, entry));
        }
        if !updated.is_empty() {
            for session in self.windows.values() {
                let store = session.store;
                let mut map = store
                    .conversation()
                    .inline_markdown_images()
                    .get_untracked();
                for (source, entry) in &updated {
                    map.insert(source.clone(), entry.clone());
                }
                store.conversation().inline_markdown_images().set(map);
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(super) fn maybe_flush_stream_deltas(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        force: bool,
    ) -> Result<(), DesktopError> {
        if self.pending_stream_deltas.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        let interval = super::STREAM_FLUSH_INTERVAL;
        let should_flush = force
            || self
                .last_stream_flush
                .is_none_or(|prev| now.saturating_duration_since(prev) >= interval);
        if should_flush {
            self.flush_pending_stream_deltas(window_id, cx)
        } else {
            let next_at = self
                .last_stream_flush
                .map(|prev| prev + interval)
                .unwrap_or_else(|| now + interval);
            self.stream_flush_at = Some(match self.stream_flush_at {
                Some(existing) => existing.min(next_at),
                None => next_at,
            });
            Ok(())
        }
    }

    pub(crate) fn flush_pending_stream_deltas(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        if self.pending_stream_deltas.is_empty() {
            self.stream_flush_at = None;
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending_stream_deltas);
        self.stream_flush_at = None;
        self.last_stream_flush = Some(Instant::now());
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_task = store.shell().active_task_id().get_untracked();
        let mut streams = store.conversation().live_streams().get_untracked();
        let mut image_texts = Vec::new();
        let mut changed = false;
        for (task_id, delta) in pending {
            if delta.reasoning.is_empty() && delta.reply.is_empty() {
                continue;
            }
            if !Self::is_task_generating(store, &task_id) {
                continue;
            }
            changed = true;
            let entry = streams
                .entry(task_id.clone())
                .or_insert_with(|| LiveTaskStreamState::empty(task_id.clone()));
            if !delta.reasoning.is_empty() {
                entry.reasoning_text.push_str(&delta.reasoning);
                if entry.reply_text.is_empty() && entry.status_label.is_empty() {
                    entry.status_label = String::from("正在思考...");
                }
            }
            if !delta.reply.is_empty() {
                entry.reply_text.push_str(&delta.reply);
                if task_id == active_task
                    && entry.reply_text.contains("![")
                    && (delta.reply.contains(')') || delta.reply.contains('\n'))
                {
                    image_texts.push(entry.reply_text.clone());
                }
            }
        }
        if changed {
            store.conversation().live_streams().set(streams);
            if !image_texts.is_empty() {
                self.schedule_inline_markdown_images(window_id, None, &image_texts);
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(super) fn retry_timeline_entry(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let task_id = store.shell().active_task_id().get_untracked();
        if Self::is_task_generating(store, &task_id) {
            self.show_toast(
                store,
                "warning",
                "当前会话正在生成回复，请等待完成或先点击停止",
            );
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
        if task_id.is_empty() {
            return Ok(());
        }
        let has_provider = store.settings().provider_ready().get_untracked()
            || self.harness_read().has_registered_provider();
        if !has_provider {
            if !store.shell().providers_initialized().get_untracked() {
                self.queue_pending_provider_init_action(
                    crate::app::PendingProviderInitAction::Retry {
                        window_id,
                        row_id: row_id.to_owned(),
                    },
                );
                self.show_toast(store, "info", "模型服务正在初始化，就绪后将自动重试...");
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
            return Err(DesktopError::Harness(HarnessError::Agent(String::from(
                "尚未配置模型服务，请先在设置中添加模型服务",
            ))));
        }

        let entries = store.conversation().timeline_entries().get_untracked();
        let Some(idx) = entries.iter().position(|e| e.id == row_id) else {
            return Ok(());
        };
        let target_turn = entries[idx]
            .user_turn_index
            .or_else(|| entries[..=idx].iter().rev().find_map(|e| e.user_turn_index));
        let Some(target_turn) = target_turn else {
            self.show_toast(store, "warning", "未找到可重试的对话轮次");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        };

        if let Some(ctx) = context {
            self.spawn_turn_worker_with_prepare(
                window_id,
                cx,
                ctx,
                task_id,
                "正在重试本轮...",
                move |exec, tid| {
                    let prepared = exec.prepare_regenerate_session(tid, Some(target_turn))?;
                    Ok((prepared.session_id.clone(), prepared))
                },
                |exec, _tid, prepared| exec.run_prepared_turn(&prepared),
            )
        } else {
            let parsed_task = TaskId::new(&task_id).map_err(HarnessError::from)?;
            let exec = self.harness_read().turn_executor();
            let prepared = exec.prepare_regenerate_session(&parsed_task, Some(target_turn))?;
            let _ = exec.run_prepared_turn(&prepared)?;
            let current_project = store.shell().active_project_id().get_untracked();
            self.sync_store_from_harness(
                store,
                (!current_project.is_empty()).then_some(current_project.as_str()),
                Some(&task_id),
                None,
            )?;
            cx.flush_reactive()?;
            Ok(())
        }
    }

    pub(super) fn inspect_live_tool(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        tool_name: &str,
        summary: &str,
        detail: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let kind = StepKind::from_tool(tool_name);
        let haystack = format!("{tool_name} {summary} {detail}");
        let focus_file = store
            .tools()
            .diff_files()
            .get_untracked()
            .into_iter()
            .map(|f| f.path)
            .chain(
                store
                    .tools()
                    .git_entries()
                    .get_untracked()
                    .into_iter()
                    .map(|e| e.path),
            )
            .chain(
                store
                    .tools()
                    .workspace_files()
                    .get_untracked()
                    .into_iter()
                    .filter(|e| !e.is_dir)
                    .map(|e| e.path),
            )
            .find(|p| !p.is_empty() && haystack.contains(p.as_str()));

        match kind {
            StepKind::Read => {
                if let Some(rel_path) = focus_file {
                    self.open_activity_detail(
                        window_id,
                        cx,
                        crate::store::WorkbenchTab::Files,
                        Some(rel_path.clone()),
                    )?;
                    return self.select_workspace_file_with_ctx(window_id, cx, None, &rel_path);
                }
                self.open_activity_detail(window_id, cx, crate::store::WorkbenchTab::Files, None)
            }
            StepKind::Search => {
                if let Some(rel_path) = focus_file {
                    self.open_activity_detail(
                        window_id,
                        cx,
                        crate::store::WorkbenchTab::Files,
                        Some(rel_path),
                    )
                } else {
                    let q = summary.trim();
                    if !q.is_empty() {
                        store.tools().workspace_search_query().set(q.to_owned());
                    }
                    self.open_activity_detail(
                        window_id,
                        cx,
                        crate::store::WorkbenchTab::Files,
                        None,
                    )
                }
            }
            StepKind::Edit | StepKind::FileChange => self.open_activity_detail(
                window_id,
                cx,
                crate::store::WorkbenchTab::Diff,
                focus_file,
            ),
            StepKind::Run => {
                self.open_activity_detail(window_id, cx, crate::store::WorkbenchTab::Terminal, None)
            }
            StepKind::Web => {
                self.open_activity_detail(window_id, cx, crate::store::WorkbenchTab::Browser, None)
            }
            StepKind::Agent => self.open_activity_detail(
                window_id,
                cx,
                crate::store::WorkbenchTab::Subagents,
                None,
            ),
            _ => Ok(()),
        }
    }

    pub(super) fn export_conversation_markdown(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let task_id = store.shell().active_task_id().get_untracked();
        if task_id.is_empty() {
            self.show_toast(store, "warning", "当前没有可导出的会话");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let entries = store.conversation().timeline_entries().get_untracked();
        if entries.is_empty() {
            self.show_toast(store, "warning", "当前会话暂无消息可导出");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let title = store
            .shell()
            .tasks()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == task_id)
            .map(|t| t.title)
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| String::from("LiliaCode 对话"));
        let markdown = build_markdown_export_from_entries(&title, &entries);
        let safe_slug: String = title
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '-'
                }
            })
            .collect();
        let slug = safe_slug.trim_matches('-');
        let file_name = if slug.is_empty() {
            format!("conversation-{task_id}.md")
        } else {
            format!("{slug}.md")
        };
        if context.is_some() {
            self.request_file_dialog(
                window_id,
                FileDialogPurpose::MarkdownExport {
                    markdown,
                    file_name,
                },
            );
        }
        Ok(())
    }

    pub(super) fn open_artifact_in_browser(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        kind: &str,
        source: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let home = self.harness_read().paths().home().to_path_buf();
        let preview_path = write_artifact_preview_file(&home, kind, source)?;
        #[cfg(not(test))]
        {
            lilia_platform::launcher::open_path(preview_path.clone()).map_err(|err| {
                DesktopError::Harness(HarnessError::Agent(format!(
                    "无法在浏览器中打开预览：{err}"
                )))
            })?;
        }
        self.show_toast(
            store,
            "info",
            format!("已在浏览器中打开预览：{}", preview_path.display()),
        );
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn open_artifact_preview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        title: &str,
        kind: &str,
        source: &str,
    ) -> Result<(), DesktopError> {
        if !kind.trim().eq_ignore_ascii_case("mermaid") {
            return self.open_artifact_in_browser(window_id, cx, kind, source);
        }
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conv = store.conversation();
        conv.artifact_preview_title().set(title.to_owned());
        conv.artifact_preview_kind().set(kind.to_owned());
        conv.artifact_preview_source().set(source.to_owned());
        conv.artifact_preview_open().set(true);
        let dialog = session.artifact_preview_dialog;
        if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let _ = cx.activate_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id), dialog);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn close_artifact_preview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let dialog_id = session.artifact_preview_dialog.stable_id();
        if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(dialog_id) {
                let _ = cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id));
            }
        }
        self.mark_artifact_preview_closed(window_id, cx)
    }

    pub(super) fn mark_artifact_preview_closed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        if conv.artifact_preview_open().get_untracked() {
            conv.artifact_preview_open().set(false);
            cx.flush_reactive()?;
        }
        Ok(())
    }
}

pub(crate) fn search_matches_for_entries(
    entries: &[crate::timeline::TimelineEntryRow],
    query: &str,
) -> Vec<String> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    entries
        .iter()
        .filter(|e| {
            e.title.to_ascii_lowercase().contains(&needle)
                || e.detail.to_ascii_lowercase().contains(&needle)
                || e.markdown.to_ascii_lowercase().contains(&needle)
        })
        .map(|e| e.id.clone())
        .collect()
}

pub(crate) fn decode_image_rgba8_bytes(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let img =
        image::load_from_memory(bytes).map_err(|err| format!("decode image failed: {err}"))?;
    let rgba = img.to_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw()))
}

fn decode_image_thumbnail_rgba8(
    bytes: &[u8],
    max_side: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    let img =
        image::load_from_memory(bytes).map_err(|err| format!("decode image failed: {err}"))?;
    let thumb = if img.width() > max_side || img.height() > max_side {
        img.thumbnail(max_side, max_side)
    } else {
        img
    };
    let rgba = thumb.to_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw()))
}

fn summarize_tool_input(tool_name: &str, input: &serde_json::Value) -> String {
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

fn preview_task_checkpoint_via_harness(
    harness: &std::sync::Arc<std::sync::RwLock<lilia_harness::LiliaHarnessRuntime>>,
    task_id: &str,
    turn_id: &str,
) -> Result<(Vec<String>, Vec<String>, String), String> {
    let parsed_task = TaskId::new(task_id).map_err(|err| err.to_string())?;
    let guard = harness.read().unwrap_or_else(|e| e.into_inner());
    let preview = guard
        .preview_task_checkpoint_restore(&parsed_task, turn_id)
        .map_err(|err| err.to_string())?;
    let mut files = Vec::new();
    let mut diff_chunks = Vec::new();
    for file in preview.files {
        let action_label = match file.action {
            lilia_harness::CheckpointFileAction::Restore => "恢复",
            lilia_harness::CheckpointFileAction::Remove => "删除",
            lilia_harness::CheckpointFileAction::Unchanged => continue,
        };
        files.push(format!("[{action_label}] {}", file.path));
        if !file.unified_diff.trim().is_empty() {
            diff_chunks.push(format!(
                "--- [{}] {}\n{}",
                action_label, file.path, file.unified_diff
            ));
        }
    }
    let diff_summary = diff_chunks.join("\n\n");
    Ok((preview.reverted_turns, files, diff_summary))
}

fn restore_task_checkpoint_via_harness(
    harness: &std::sync::Arc<std::sync::RwLock<lilia_harness::LiliaHarnessRuntime>>,
    task_id: &str,
    turn_id: &str,
    rewind_conversation: bool,
) -> Result<(usize, usize), String> {
    let parsed_task = TaskId::new(task_id).map_err(|err| err.to_string())?;
    let guard = harness.read().unwrap_or_else(|e| e.into_inner());
    let outcome = guard
        .restore_task_checkpoint_with_options(&parsed_task, turn_id, rewind_conversation)
        .map_err(|err| err.to_string())?;
    Ok((outcome.restored_files.len(), outcome.removed_files.len()))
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

pub(crate) fn extract_approval_rule_scope(
    tool_name: &str,
    summary: &str,
    fallback_pattern: Option<&str>,
) -> (Option<String>, Option<String>) {
    let tool_lower = tool_name.trim().to_ascii_lowercase();
    let trimmed_summary = summary.trim();
    let fallback = fallback_pattern
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let parsed_json = trimmed_summary
        .starts_with('{')
        .then(|| serde_json::from_str::<serde_json::Value>(trimmed_summary).ok())
        .flatten();

    let is_shell_tool = matches!(
        tool_lower.as_str(),
        "terminal.exec"
            | "bash"
            | "shell"
            | "run_command"
            | "terminal"
            | "execute"
            | "exec"
            | "cmd"
            | "powershell"
    ) || tool_lower.contains("bash")
        || tool_lower.contains("shell")
        || tool_lower.contains("command")
        || tool_lower.contains("terminal")
        || tool_lower.contains("exec");

    if is_shell_tool {
        let json_cmd = parsed_json.as_ref().and_then(|val| {
            val.get("command")
                .or_else(|| val.get("cmd"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        let mut line = json_cmd
            .as_deref()
            .unwrap_or_else(|| trimmed_summary.lines().next().unwrap_or("").trim())
            .trim();
        for prefix in ["执行命令:", "执行命令：", "命令:", "命令：", "Run:", "run:"] {
            if let Some(rest) = line.strip_prefix(prefix) {
                line = rest.trim();
                break;
            }
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let cmd_prefix = if let Some(first) = tokens.first() {
            let clean_first = first.trim_matches(|c| c == '"' || c == '\'' || c == '`');
            if clean_first.is_empty() || clean_first.starts_with('{') {
                None
            } else if tokens.len() >= 2
                && matches!(
                    clean_first.to_ascii_lowercase().as_str(),
                    "cargo"
                        | "git"
                        | "npm"
                        | "pnpm"
                        | "yarn"
                        | "python"
                        | "python3"
                        | "pytest"
                        | "go"
                        | "docker"
                        | "kubectl"
                        | "uv"
                        | "pip"
                        | "rustup"
                )
            {
                let second = tokens[1].trim_matches(|c| c == '"' || c == '\'' || c == '`');
                if !second.is_empty() && !second.starts_with('-') {
                    Some(format!("{clean_first} {second}"))
                } else {
                    Some(clean_first.to_owned())
                }
            } else {
                Some(clean_first.to_owned())
            }
        } else {
            None
        };
        return (cmd_prefix.or(fallback), None);
    }

    let is_file_tool = tool_lower.starts_with("workspace.")
        || tool_lower == "coding.apply_patch"
        || matches!(
            tool_lower.as_str(),
            "read_file"
                | "write_file"
                | "edit_file"
                | "replace_file_content"
                | "multi_replace_file_content"
                | "apply_patch"
                | "delete_file"
                | "list_dir"
                | "search_files"
                | "find_by_name"
                | "grep_search"
                | "glob"
        )
        || tool_lower.contains("file")
        || tool_lower.contains("dir")
        || tool_lower.contains("path")
        || tool_lower.contains("patch")
        || tool_lower.contains("edit")
        || tool_lower.contains("write")
        || tool_lower.contains("read");

    if is_file_tool {
        let mut candidate_path = parsed_json.as_ref().and_then(|val| {
            [
                "path",
                "file_path",
                "target_path",
                "new_path",
                "old_path",
                "directory",
                "dir",
            ]
            .into_iter()
            .find_map(|key| val.get(key).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.replace('\\', "/"))
        });
        if candidate_path.is_none() {
            for raw_tok in trimmed_summary.split_whitespace() {
                let tok = raw_tok.trim_matches(|c: char| {
                    matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']')
                });
                if tok.is_empty() || tok.starts_with('{') || tok.contains("://") {
                    continue;
                }
                if tok.contains('/') || tok.contains('\\') || tok.contains('.') {
                    candidate_path = Some(tok.replace('\\', "/"));
                    break;
                }
            }
        }
        let glob = candidate_path.map(|path| {
            let trimmed = path.trim_end_matches('/');
            if let Some((parent, _file)) = trimmed.rsplit_once('/') {
                if parent.is_empty() {
                    trimmed.to_owned()
                } else {
                    format!("{parent}/**")
                }
            } else {
                trimmed.to_owned()
            }
        });
        return (None, glob.or(fallback));
    }

    (fallback, None)
}

pub(crate) fn parse_unified_diff_to_hunks(raw: &str) -> Vec<DiffHunk> {
    let mut hunks = Vec::new();
    let mut current_header: Option<String> = None;
    let mut current_lines: Vec<DiffLine> = Vec::new();
    let mut old_line: u32 = 1;
    let mut new_line: u32 = 1;
    let mut saw_diff_marker = false;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("@@")
            && (rest.is_empty() || rest.starts_with(' ') || rest.starts_with('-'))
        {
            if let Some(header) = current_header.take()
                && !current_lines.is_empty()
            {
                hunks.push(DiffHunk::new(header, std::mem::take(&mut current_lines)));
            }
            saw_diff_marker = true;
            current_header = Some(line.to_owned());
            if let Some((old_part, new_part)) = rest.split_once('+') {
                if let Some(num) = old_part
                    .trim()
                    .trim_start_matches('-')
                    .split(',')
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    old_line = num;
                }
                if let Some(num) = new_part
                    .trim()
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    new_line = num;
                }
            }
            continue;
        }
        if line.starts_with("+++ ") || line.starts_with("--- ") || line.starts_with("diff --git ") {
            saw_diff_marker = true;
            if current_header.is_none() && !current_lines.is_empty() {
                current_lines.clear();
            }
            if let Some(path) = line
                .strip_prefix("+++ ")
                .or_else(|| line.strip_prefix("--- "))
            {
                let cleaned = path
                    .trim_start_matches("b/")
                    .trim_start_matches("a/")
                    .trim();
                if !cleaned.is_empty() && cleaned != "/dev/null" {
                    current_header = Some(format!("文件 {cleaned}"));
                }
            }
            continue;
        }
        if !saw_diff_marker {
            continue;
        }
        if let Some(added) = line.strip_prefix('+') {
            if current_header.is_none() {
                current_header = Some(String::from("变更预览"));
            }
            current_lines.push(DiffLine::added(new_line, added));
            new_line = new_line.saturating_add(1);
        } else if let Some(removed) = line.strip_prefix('-') {
            if current_header.is_none() {
                current_header = Some(String::from("变更预览"));
            }
            current_lines.push(DiffLine::removed(old_line, removed));
            old_line = old_line.saturating_add(1);
        } else if current_header.is_some() {
            let ctx = line.strip_prefix(' ').unwrap_or(line);
            current_lines.push(DiffLine::context(old_line, new_line, ctx));
            old_line = old_line.saturating_add(1);
            new_line = new_line.saturating_add(1);
        }
    }

    if !current_lines.is_empty() {
        let header = current_header.unwrap_or_else(|| String::from("变更预览"));
        hunks.push(DiffHunk::new(header, current_lines));
    }

    if saw_diff_marker { hunks } else { Vec::new() }
}

pub(crate) fn build_markdown_export_from_entries(
    title: &str,
    entries: &[crate::timeline::TimelineEntryRow],
) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {title}\n\n"));
    for entry in entries {
        let heading = match entry.role() {
            TimelineRole::User => "## 用户",
            TimelineRole::Reply => "## 助手",
            TimelineRole::Step(_) | TimelineRole::Group => "### 工具调用",
        };
        out.push_str(heading);
        if !entry.title.trim().is_empty()
            && !matches!(entry.role(), TimelineRole::User | TimelineRole::Reply)
        {
            out.push_str(&format!(" · {}", entry.title.trim()));
        }
        out.push_str("\n\n");
        let body = if !entry.markdown.trim().is_empty() {
            entry.markdown.trim()
        } else {
            entry.detail.trim()
        };
        if !body.is_empty() {
            out.push_str(body);
            out.push_str("\n\n");
        }
    }
    out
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

pub(crate) fn write_artifact_preview_file(
    home: &Path,
    kind: &str,
    source: &str,
) -> Result<PathBuf, DesktopError> {
    static PREVIEW_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let previews_dir = home.join("artifacts").join("previews");
    std::fs::create_dir_all(&previews_dir).map_err(|err| {
        DesktopError::Harness(HarnessError::Agent(format!("无法创建预览目录：{err}")))
    })?;
    let ext = match kind.trim().to_ascii_lowercase().as_str() {
        "svg" => "svg",
        _ => "html",
    };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = PREVIEW_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file_path = previews_dir.join(format!("preview-{ts}-{seq}.{ext}"));
    let lower_source = source.to_ascii_lowercase();
    let content = if ext == "svg"
        || lower_source.contains("<html")
        || lower_source.contains("<!doctype")
    {
        source.to_owned()
    } else {
        format!(
            "<!doctype html>\n<html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"></head><body>\n{source}\n</body></html>\n"
        )
    };
    std::fs::write(&file_path, content).map_err(|err| {
        DesktopError::Harness(HarnessError::Agent(format!("无法写入预览文件：{err}")))
    })?;
    Ok(file_path)
}
