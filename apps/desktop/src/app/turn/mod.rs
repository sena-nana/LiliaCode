mod checkpoints_and_media;
mod interactions;
mod replacement;
pub(in crate::app) mod session_activity;
mod streaming;
mod undos;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lilia_harness::{
    AgentEvent, AskUserAnswer, ContextCompactionReport, ConversationId, ConversationStreamHandle,
    EditorContext, HarnessError, InteractionRequest, LiveTerminalChunk, ModelStreamEvent,
    PermissionDecision, PermissionDecisionKind, PermissionRule, PermissionRuleAction,
    ReasoningEffort, TerminalStreamKind, TimelineAttachedFile, approve_plan_resolution,
    build_ask_user_resolution, cancel_interaction_resolution, new_turn_id, parse_ask_user_form,
    parse_plan_submission, reject_plan_with_feedback_resolution,
};
use nana_ui::RuntimeProgramContext;
use nana_ui::runtime::view::StorePath;
use nana_ui::runtime::{AppContext, Entity, NativeMarkdown, OverlayHost};
use nana_ui_platform::WindowId;

use crate::composer::{
    attachments_to_content_parts, expand_prompt_mentions_with_mcp, format_mcp_resource_value,
    format_prompt_with_attachments, parse_slash_command, unrecognized_slash_command,
};
use crate::messages::{
    ConversationMsg, DesktopMessage, SettingsMsg, ShellMsg, TerminalBrowserMsg, WorkplaceMsg,
};
use crate::store::{
    AskUserCardRow, AskUserOptionRow, AskUserQuestionRow, ComposerStoreStoreFields,
    ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields, FilesStoreStoreFields,
    GitStoreStoreFields, InteractionsStoreStoreFields, LiveConversationStreamState,
    LiveStreamStoreStoreFields, PlanReviewCardRow, PlanStepRow, ReplacementWish,
    SettingsStoreStoreFields, ShellStoreStoreFields, TerminalStoreStoreFields,
    TimelineStoreStoreFields, ToolsStoreStoreFields, WorkbenchStoreStoreFields, WorkbenchTab,
    WorkplaceStoreStoreFields, has_blocking_interaction_untracked, lilia_permission_mode_key,
    parse_lilia_permission_mode, permission_mode_label_zh,
};
use crate::timeline::{StepKind, TimelineRole};

use self::streaming::attached_files;
use super::coding::{forget_skipped_editor_files, skip_editor_files};
use super::file_dialog::FileDialogPurpose;
use super::workplace::prepare_directory;
use super::{ApprovalResolution, DesktopError, EditedMessage, LiliaDesktopApp, SubmittedDraft};

pub(crate) use checkpoints_and_media::{
    OUTDATED, decode_image_rgba8_bytes, refresh_search_matches, search_matches_for_entries,
};
#[cfg(test)]
pub(crate) use checkpoints_and_media::{
    build_markdown_export_from_entries, write_artifact_preview_file,
};
#[cfg(test)]
pub(crate) use interactions::build_ask_user_answers;
pub(crate) use interactions::{extract_approval_rule_scope, interaction_rows_from_requests};
pub(crate) use undos::UndoingConversations;

impl LiliaDesktopApp {
    pub(in crate::app) fn handle_conversation_message(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        message: ConversationMsg,
    ) -> Result<(), DesktopError> {
        if message.mutation_policy()
            == crate::messages::ConversationMutationPolicy::RequiresWritableActiveConversation
        {
            let active_conversation = self
                .windows
                .get(&window_id)
                .map(|s| s.store.shell().active_conversation_id().get_untracked())
                .unwrap_or_default();
            if self.guard_conversation_writable(window_id, cx, &active_conversation)? {
                return Ok(());
            }
        }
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
            ConversationMsg::FilesDropped {
                composer,
                files,
                folders,
            } => self.take_dropped(window_id, cx, context, composer, files, folders),
            ConversationMsg::DraggedFoldersCounted { paths, folders } => {
                if let Some(drag) = &mut self.composer.file_drag
                    && drag.paths == paths
                {
                    drag.folders = Some(folders);
                    self.show_file_drag(window_id, cx);
                }
                Ok(())
            }
            ConversationMsg::FilesAdded {
                conversation,
                added,
            } => self.take_added_files(window_id, cx, context, &conversation, *added),
            ConversationMsg::CloseRefusedFiles => {
                if let Some(store) = self.live_store(window_id, cx) {
                    let refused = store.conversation().composer().refused_files();
                    let active = store.shell().active_conversation_id().get_untracked();
                    refused.update(|refused| {
                        refused.remove(&active);
                    });
                    cx.flush_reactive()?;
                    self.focus_composer(window_id, cx);
                }
                Ok(())
            }
            ConversationMsg::RemoveComposerAttachment(id) => {
                self.remove_composer_attachment(window_id, cx, &id)
            }
            ConversationMsg::ComposerFocused => {
                self.sync_editor_selection(window_id, cx);
                cx.flush_reactive()?;
                Ok(())
            }
            ConversationMsg::SkipEditorFile(path) => {
                self.skip_editor_file(window_id, path);
                cx.flush_reactive()?;
                Ok(())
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
            ConversationMsg::StreamReasoningDelta {
                conversation_id,
                delta,
            } => self.handle_stream_reasoning_delta(window_id, cx, &conversation_id, &delta),
            ConversationMsg::StreamTextDelta {
                conversation_id,
                delta,
            } => self.handle_stream_text_delta(window_id, cx, &conversation_id, &delta),
            ConversationMsg::StreamStatusNote {
                conversation_id,
                note,
            } => self.handle_stream_status_note(window_id, cx, &conversation_id, &note),
            ConversationMsg::StreamToolCallStarted {
                conversation_id,
                call_id,
                tool_name,
                summary,
            } => self.handle_stream_tool_call_started(
                window_id,
                &conversation_id,
                &call_id,
                &tool_name,
                &summary,
                cx,
            ),
            ConversationMsg::StreamToolCallFinished {
                conversation_id,
                call_id,
                ok,
                detail,
            } => self.handle_stream_tool_call_finished(
                window_id,
                &conversation_id,
                &call_id,
                ok,
                &detail,
                cx,
            ),
            ConversationMsg::TurnFinished {
                conversation_id,
                status_note,
                error,
                cancelled,
                completed_cleanly,
            } => self.handle_turn_finished(
                window_id,
                cx,
                &conversation_id,
                status_note,
                error,
                cancelled,
                completed_cleanly,
            ),
            ConversationMsg::StopGeneration => self.stop_generation(window_id, cx),
            ConversationMsg::StopConversationGeneration(conversation_id) => {
                self.stop_conversation_generation(window_id, cx, &conversation_id)
            }
            ConversationMsg::TogglePlanMode => self.toggle_plan_mode(window_id, cx),
            ConversationMsg::CompactActiveSession => {
                self.compact_active_session_with_ctx(window_id, cx, context)
            }
            ConversationMsg::CompactSessionCompleted {
                conversation_id,
                result,
            } => self.handle_compact_session_completed(window_id, cx, &conversation_id, result),
            ConversationMsg::ForkActiveSession => {
                self.fork_conversation_at_turn(window_id, cx, None)
            }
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
                        .overlays()
                        .checkpoint_restore_rewind_conversation()
                        .set(rewind);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            ConversationMsg::SetRestoreAnyway { path, anyway } => {
                self.set_restore_anyway(window_id, cx, &path, anyway)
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
            ConversationMsg::DroppedAnswersRead {
                replacement,
                dropped,
            } => self.handle_dropped_answers(window_id, cx, context, &replacement, dropped),
            ConversationMsg::ReplaceAnswers { restore_files } => {
                self.replace_answers(window_id, cx, context, restore_files)
            }
            ConversationMsg::CancelReplaceAnswers => self.cancel_replacement(window_id, cx),
            ConversationMsg::DroppedFilesRestored {
                replacement,
                restored,
            } => self.handle_dropped_files_restored(window_id, cx, context, &replacement, restored),
            ConversationMsg::CloseCheckpointRestoreDialog => {
                self.close_checkpoint_restore_dialog(window_id, cx)
            }
            ConversationMsg::MarkCheckpointRestoreDialogClosed => {
                self.mark_checkpoint_restore_dialog_closed(window_id, cx)
            }
            ConversationMsg::CodeCheckpointPreviewLoaded {
                conversation_id,
                turn_id,
                result,
            } => self.handle_code_checkpoint_preview_loaded(
                window_id,
                cx,
                &conversation_id,
                &turn_id,
                result,
            ),
            ConversationMsg::CodeCheckpointRestored {
                conversation_id,
                turn_id,
                rewind_conversation,
                result,
            } => self.handle_code_checkpoint_restored(
                window_id,
                cx,
                context,
                &conversation_id,
                &turn_id,
                rewind_conversation,
                result,
            ),
            ConversationMsg::TakeBackUndo { undo_id } => {
                self.take_back_undo(window_id, cx, context, &undo_id)
            }
            ConversationMsg::UndoTakenBack { result } => {
                self.handle_undo_taken_back(window_id, cx, context, result)
            }
            ConversationMsg::UndosChanged(conversation_id) => {
                self.sync_undos(window_id, cx, &conversation_id)
            }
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
                        .interactions()
                        .ask_user_free_texts()
                        .get_untracked();
                    map.insert(key, value);
                    session
                        .store
                        .conversation()
                        .interactions()
                        .ask_user_free_texts()
                        .set(map);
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
                        .interactions()
                        .plan_revision_feedbacks()
                        .get_untracked();
                    map.insert(interaction_id, value);
                    session
                        .store
                        .conversation()
                        .interactions()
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
                            .interactions()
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
                    shown: None,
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
                        .interactions()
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
                        .interactions()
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
                    shown: None,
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
                    let mut ids = conv.live().expanded_live_tool_ids().get_untracked();
                    if ids.iter().any(|id| id == &call_id) {
                        ids.retain(|id| id != &call_id);
                    } else {
                        ids.push(call_id);
                    }
                    conv.live().expanded_live_tool_ids().set(ids);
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
            ConversationMsg::DraftPromptChanged(next_text) => {
                self.note_typing(window_id);
                self.composer.prompt_history_cursor = None;
                self.set_active_draft_prompt(window_id, cx, next_text);
                self.timers.draft_persist_at = Some(Instant::now() + Duration::from_millis(800));
                Ok(())
            }
            ConversationMsg::GlobalUsageLoaded(overview) => {
                if let Some(session) = self.windows.get(&window_id)
                    && session.store.settings().global_usage().get_untracked() != *overview
                {
                    session.store.settings().global_usage().set(*overview);
                    cx.flush_reactive()?;
                }
                Ok(())
            }
            ConversationMsg::AnswerTaskApproval {
                session_id,
                turn_id,
                action_id,
                version,
                approved,
                shown,
            } => {
                let resolution = ApprovalResolution {
                    session_id,
                    turn_id,
                    action_id,
                    version,
                    approved,
                    shown: Some(shown),
                };
                match context {
                    Some(ctx) => self.start_async_approval(window_id, cx, ctx, resolution),
                    None => self.resolve_approval(window_id, cx, resolution),
                }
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
                    shown: None,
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
                    shown: None,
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
            ConversationMsg::SessionActivitySynced(activity) => {
                self.apply_session_activity(window_id, cx, *activity)
            }
            ConversationMsg::SubagentApprovalsSynced(rows) => {
                self.apply_subagent_approvals(window_id, cx, rows)
            }
            ConversationMsg::DecideSubagentApproval { id, choice } => {
                self.decide_subagent_approval(window_id, cx, id, choice)
            }
            ConversationMsg::StopAgentProcess(process_id) => {
                self.stop_agent_process(window_id, cx, &process_id)
            }
            ConversationMsg::SetSessionCostLimit(cents) => {
                self.set_session_cost_limit(window_id, cx, cents)
            }
            ConversationMsg::SetConversationPermissionMode(mode_key) => {
                self.set_conversation_permission_mode(window_id, cx, &mode_key)
            }
            ConversationMsg::SetConversationModelOverride { provider_id, model } => {
                self.set_conversation_model_override(window_id, cx, provider_id, model)
            }
            ConversationMsg::SetConversationReasoningEffort(effort_key) => {
                self.set_conversation_reasoning_effort(window_id, cx, &effort_key)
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
                let Some(store) = self.live_store(window_id, cx) else {
                    return Ok(());
                };
                if let Some(ctx) = context {
                    self.start_async_submit_prompt(window_id, cx, ctx, Some(prompt), false)?;
                } else {
                    self.set_active_draft_prompt(window_id, cx, prompt);
                    self.show_toast(store, "info", format!("已载入技能 `{skill_name}`"));
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(())
            }
        }
    }

    pub(in crate::app) fn is_conversation_generating(
        store: nana_ui::runtime::view::Store<crate::store::WorkbenchStore>,
        conversation_id: &str,
    ) -> bool {
        !conversation_id.is_empty()
            && store
                .conversation()
                .live()
                .generating_conversation_ids()
                .get_untracked()
                .iter()
                .any(|id| id == conversation_id)
    }

    pub(in crate::app) fn conversation_read_only_reason(
        &self,
        store: nana_ui::runtime::view::Store<crate::store::WorkbenchStore>,
        conversation_id: &str,
    ) -> Option<lilia_harness::ConversationReadOnlyReason> {
        if conversation_id.is_empty() {
            return None;
        }
        if let Some(reason) =
            crate::store::conversation_read_only_reason_untracked(store, conversation_id)
        {
            return Some(reason);
        }
        ConversationId::new(conversation_id)
            .ok()
            .and_then(|parsed| {
                match self
                    .harness_read()
                    .conversation_access_state(&parsed)
                    .ok()?
                {
                    lilia_harness::ConversationAccessState::Writable => None,
                    lilia_harness::ConversationAccessState::ReadOnly(reason) => Some(reason),
                }
            })
    }

    pub(in crate::app) fn guard_conversation_writable(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        let Some(reason) = self.conversation_read_only_reason(store, conversation_id) else {
            return Ok(false);
        };
        self.show_toast(store, "warning", reason.user_message());
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(true)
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
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if self.guard_conversation_writable(window_id, cx, &active_conversation)? {
            return Ok(());
        }
        let prompt = store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked();
        let trimmed_prompt = prompt.trim();
        let is_beside = !store.shell().active_tab().get_untracked().is_full_page();
        if is_beside && self.take_plugin_command(window_id, cx, store, trimmed_prompt)? {
            return Ok(());
        }
        if Self::is_conversation_generating(store, &active_conversation) {
            return self.enqueue_active_composer_prompt(window_id, cx);
        }
        if trimmed_prompt.is_empty() {
            self.show_toast(store, "warning", "请先输入任务指令后再发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let attachments_empty = store
            .conversation()
            .composer()
            .composer_attachments()
            .get_untracked()
            .is_empty();
        if attachments_empty && is_beside {
            if self.execute_slash_command(window_id, cx, None, trimmed_prompt)? {
                return Ok(());
            }
            let skills = store
                .conversation()
                .composer()
                .discovered_skills()
                .get_untracked();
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

        if self.hold_for_parallel_work(window_id, cx, store, &active_conversation, None) {
            cx.flush_reactive()?;
            return Ok(());
        }

        let editor = self.capture_editor_context(window_id, cx);
        let current_project = store.shell().active_project_id().get_untracked();
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        if self.guard_conversation_writable(window_id, cx, &current_conversation)? {
            return Ok(());
        }
        let (project_id, conversation_id) = if current_conversation.is_empty() {
            let (pid, tid) = self.begin_conversation(window_id, &current_project)?;
            (pid, tid)
        } else {
            (current_project, current_conversation)
        };

        let parsed_conversation =
            ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let guard = self.harness_read();
        let workspace_root = guard
            .prepare_conversation_workspace(&parsed_conversation, &prompt)?
            .directory;
        let expanded_prompt =
            expand_prompt_mentions_with_mcp(&prompt, workspace_root.as_deref(), |server, uri| {
                guard
                    .read_mcp_resource(&parsed_conversation, server, uri)
                    .map(|val| format_mcp_resource_value(&val))
                    .map_err(|e| e.to_string())
            });
        let _result = guard.run_conversation_prompt_with_editor(
            &parsed_conversation,
            &expanded_prompt,
            Vec::new(),
            editor,
            new_turn_id(),
        )?;
        drop(guard);
        forget_skipped_editor_files(store, &active_conversation);
        self.record_prompt_history(&prompt);
        self.clear_active_draft(window_id, cx);
        self.persistence.remove_conversation_draft(&conversation_id);
        self.persist_drafts_sync();
        self.sync_store_from_harness(
            window_id,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&conversation_id),
            None,
        )?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn sync_active_queued_prompts_to_store(
        &self,
        store: nana_ui::runtime::view::Store<crate::store::WorkbenchStore>,
        active_conversation_id: &str,
    ) {
        let next = if active_conversation_id.is_empty() {
            Vec::new()
        } else {
            self.persistence
                .queued_prompts()
                .get(active_conversation_id)
                .cloned()
                .unwrap_or_default()
        };
        if store
            .conversation()
            .composer()
            .queued_prompts()
            .get_untracked()
            != next
        {
            store.conversation().composer().queued_prompts().set(next);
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
            .composer()
            .editing_user_turn_index()
            .get_untracked()
            .is_some()
        {
            self.show_toast(store, "warning", "正在生成回复，暂不支持编辑历史消息");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if active_conversation.is_empty() {
            return Ok(());
        }
        if self.guard_conversation_writable(window_id, cx, &active_conversation)? {
            return Ok(());
        }
        let raw_prompt = store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked();
        let attachments = store
            .conversation()
            .composer()
            .composer_attachments()
            .get_untracked();
        if raw_prompt.trim().is_empty() && attachments.is_empty() {
            self.show_toast(store, "warning", "请先输入任务指令后再发送");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let editor = self.capture_editor_context(window_id, cx);
        self.clear_active_draft(window_id, cx);
        self.persistence
            .remove_conversation_draft(&active_conversation);
        self.enqueue_prompt(store, &active_conversation, raw_prompt, attachments, editor);
        forget_skipped_editor_files(store, &active_conversation);
        self.show_toast(store, "info", "已加入待发送队列，当前回复完成后将自动发送");
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn enqueue_prompt(
        &mut self,
        store: nana_ui::runtime::view::Store<crate::store::WorkbenchStore>,
        conversation_id: &str,
        prompt: String,
        attachments: Vec<crate::store::ComposerAttachmentRow>,
        editor: Option<EditorContext>,
    ) -> String {
        let item = self.queued_prompt(prompt, attachments, editor);
        let id = item.id.clone();
        self.persistence
            .queued_prompts_mut()
            .entry(conversation_id.to_owned())
            .or_default()
            .push(item);
        self.persist_drafts_sync();
        self.sync_active_queued_prompts_to_store(store, conversation_id);
        id
    }

    fn queued_prompt(
        &self,
        prompt: String,
        attachments: Vec<crate::store::ComposerAttachmentRow>,
        editor: Option<EditorContext>,
    ) -> crate::store::QueuedPromptItem {
        let seq = &self.composer.next_queued_prompt_seq;
        crate::store::QueuedPromptItem {
            id: format!("queue-{}", seq.fetch_add(1, Ordering::Relaxed)),
            prompt,
            attachments,
            editor,
        }
    }

    pub fn edit_queued_prompt(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        item_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if active_conversation.is_empty() {
            return Ok(());
        }
        let removed = if let Some(queue) = self
            .persistence
            .queued_prompts_mut()
            .get_mut(&active_conversation)
        {
            let item = queue
                .iter()
                .position(|entry| entry.id == item_id)
                .map(|pos| queue.remove(pos));
            if queue.is_empty() {
                self.persistence
                    .queued_prompts_mut()
                    .remove(&active_conversation);
            }
            item
        } else {
            None
        };
        let Some(item) = removed else {
            return Ok(());
        };
        let existing_draft = store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked();
        let next_draft = if existing_draft.trim().is_empty() {
            item.prompt
        } else if item.prompt.trim().is_empty() {
            existing_draft
        } else {
            format!("{}\n\n{}", item.prompt, existing_draft)
        };
        self.set_active_draft_prompt(window_id, cx, next_draft);
        if !item.attachments.is_empty() {
            let mut next_attachments = store
                .conversation()
                .composer()
                .composer_attachments()
                .get_untracked();
            next_attachments.extend(item.attachments);
            self.set_active_draft_attachments(window_id, cx, next_attachments);
        }
        self.persist_drafts_sync();
        self.sync_active_queued_prompts_to_store(store, &active_conversation);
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
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if active_conversation.is_empty() {
            return Ok(());
        }
        let removed = if let Some(queue) = self
            .persistence
            .queued_prompts_mut()
            .get_mut(&active_conversation)
        {
            let item = queue
                .iter()
                .position(|entry| entry.id == item_id)
                .map(|pos| queue.remove(pos));
            if queue.is_empty() {
                self.persistence
                    .queued_prompts_mut()
                    .remove(&active_conversation);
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
            self.sync_active_queued_prompts_to_store(store, &active_conversation);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn steer_queued_prompt(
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
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if active_conversation.is_empty() {
            return Ok(());
        }
        let moved = if let Some(queue) = self
            .persistence
            .queued_prompts_mut()
            .get_mut(&active_conversation)
        {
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
        self.sync_active_queued_prompts_to_store(store, &active_conversation);
        if Self::is_conversation_generating(store, &active_conversation) {
            self.composer
                .steer_queued_conversation_ids
                .insert(active_conversation.clone());
            self.stop_conversation_generation(window_id, cx, &active_conversation)?;
            self.show_toast(store, "info", "正在中断当前步骤以立即发送排队消息...");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if let Some(item) = self.take_next_queued_prompt(store, &active_conversation) {
            if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
                self.dispatch_queued_prompt_async(
                    window_id,
                    cx,
                    &dispatch_ctx,
                    &active_conversation,
                    item,
                )?;
            } else {
                self.dispatch_queued_prompt_sync(window_id, cx, &active_conversation, item)?;
            }
        }
        Ok(())
    }

    /// Takes the next message off the queue of `conversation_id`.
    pub(in crate::app) fn take_next_queued_prompt(
        &mut self,
        store: nana_ui::runtime::view::Store<crate::store::WorkbenchStore>,
        conversation_id: &str,
    ) -> Option<crate::store::QueuedPromptItem> {
        let queue = self
            .persistence
            .queued_prompts_mut()
            .get_mut(conversation_id)?;
        let item = (!queue.is_empty()).then(|| queue.remove(0));
        if queue.is_empty() {
            self.persistence
                .queued_prompts_mut()
                .remove(conversation_id);
        }
        self.persist_drafts_sync();
        if store.shell().active_conversation_id().get_untracked() == conversation_id {
            self.sync_active_queued_prompts_to_store(store, conversation_id);
        }
        item
    }

    fn user_turns(&self, conversation_id: &str) -> Vec<String> {
        let Ok(conversation) = ConversationId::new(conversation_id) else {
            return Vec::new();
        };
        let workspaces = self.harness_read().workspaces();
        workspaces.user_turns(&conversation).unwrap_or_default()
    }

    /// Whether the message that was sent as `turn_id` is part of the conversation.
    fn is_message_recorded(&self, conversation_id: &str, turn_id: &str) -> bool {
        let workspaces = self.harness_read().workspaces();
        ConversationId::new(conversation_id).is_ok_and(|conversation| {
            let recorded = workspaces.has_message(&conversation, turn_id);
            recorded.unwrap_or_default()
        })
    }

    pub(in crate::app) fn put_back_queued_prompt(
        &mut self,
        window_id: WindowId,
        conversation_id: &str,
        item: crate::store::QueuedPromptItem,
        place: usize,
    ) {
        self.keep_queued_prompt(conversation_id, item, place);
        self.persist_drafts_sync();
        if let Some(session) = self.windows.get(&window_id) {
            let active_conversation = session
                .store
                .shell()
                .active_conversation_id()
                .get_untracked();
            self.sync_active_queued_prompts_to_store(session.store, &active_conversation);
        }
    }

    fn keep_queued_prompt(
        &mut self,
        conversation_id: &str,
        item: crate::store::QueuedPromptItem,
        place: usize,
    ) {
        let queues = self.persistence.queued_prompts_mut();
        let queue = queues.entry(conversation_id.to_owned()).or_default();
        queue.insert(place.min(queue.len()), item);
    }

    pub(super) fn dispatch_queued_prompt_async(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: &RuntimeProgramContext<DesktopMessage>,
        conversation_id: &str,
        item: crate::store::QueuedPromptItem,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get(&window_id)
            && self
                .conversation_read_only_reason(session.store, conversation_id)
                .is_some()
        {
            return Ok(());
        }
        let trimmed_raw = item.prompt.trim().to_owned();
        let attachments = item.attachments.clone();
        let editor = item.editor.clone();
        let attached_files = attached_files(editor.as_ref());
        if attachments.is_empty() && trimmed_raw.starts_with('/') {
            let is_active_conversation = self.windows.get(&window_id).is_some_and(|s| {
                s.store.shell().active_conversation_id().get_untracked() == conversation_id
            });
            let skills = self
                .windows
                .get(&window_id)
                .map(|s| {
                    s.store
                        .conversation()
                        .composer()
                        .discovered_skills()
                        .get_untracked()
                })
                .unwrap_or_default();
            if is_active_conversation
                && parse_slash_command(&trimmed_raw, &skills).is_some()
                && self.execute_slash_command(window_id, cx, Some(context), &trimmed_raw)?
            {
                self.persist_drafts_sync();
                return Ok(());
            }
        }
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
        let turn_id = new_turn_id();
        let sent_as = turn_id.clone();
        let spawn_res = self.spawn_turn_worker_with_prompt(
            window_id,
            cx,
            context,
            conversation_id.to_owned(),
            "正在发送排队消息...",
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
                let effective_prompt = format_prompt_with_attachments(&expanded_raw, &attachments);
                exec.run_conversation_prompt_with_editor(
                    tid,
                    &effective_prompt,
                    parts,
                    editor,
                    turn_id,
                )
            },
        );
        if spawn_res.is_err() {
            self.put_back_queued_prompt(window_id, conversation_id, item, 0);
        } else {
            self.show_attached_files(window_id, conversation_id, attached_files);
            self.record_prompt_history(&item.prompt);
            self.persist_drafts_sync();
            self.composer
                .sent_from_queue
                .insert(conversation_id.to_owned(), (item, sent_as));
        }
        spawn_res
    }

    pub(crate) fn dispatch_queued_prompt_sync(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        item: crate::store::QueuedPromptItem,
    ) -> Result<(), DesktopError> {
        if let Some(session) = self.windows.get(&window_id)
            && self
                .conversation_read_only_reason(session.store, conversation_id)
                .is_some()
        {
            return Ok(());
        }
        let trimmed_raw = item.prompt.trim().to_owned();
        if item.attachments.is_empty() && trimmed_raw.starts_with('/') {
            let is_active_conversation = self.windows.get(&window_id).is_some_and(|s| {
                s.store.shell().active_conversation_id().get_untracked() == conversation_id
            });
            let skills = self
                .windows
                .get(&window_id)
                .map(|s| {
                    s.store
                        .conversation()
                        .composer()
                        .discovered_skills()
                        .get_untracked()
                })
                .unwrap_or_default();
            if is_active_conversation
                && parse_slash_command(&trimmed_raw, &skills).is_some()
                && self.execute_slash_command(window_id, cx, None, &trimmed_raw)?
            {
                self.persist_drafts_sync();
                return Ok(());
            }
        }
        let parsed_conversation =
            ConversationId::new(conversation_id).map_err(HarnessError::from)?;
        let run_res = {
            let guard = self.harness_read();
            guard
                .prepare_conversation_workspace(&parsed_conversation, &trimmed_raw)
                .and_then(|prepared| {
                    let expanded_raw = expand_prompt_mentions_with_mcp(
                        &trimmed_raw,
                        prepared.directory.as_deref(),
                        |server, uri| {
                            guard
                                .read_mcp_resource(&parsed_conversation, server, uri)
                                .map(|val| format_mcp_resource_value(&val))
                                .map_err(|e| e.to_string())
                        },
                    );
                    let effective_prompt =
                        format_prompt_with_attachments(&expanded_raw, &item.attachments);
                    let parts = attachments_to_content_parts(&item.attachments);
                    guard.run_conversation_prompt_with_editor(
                        &parsed_conversation,
                        &effective_prompt,
                        parts,
                        item.editor.clone(),
                        new_turn_id(),
                    )
                })
        };
        if let Err(err) = run_res {
            self.put_back_queued_prompt(window_id, conversation_id, item, 0);
            return Err(DesktopError::Harness(err));
        }
        self.record_prompt_history(&item.prompt);
        self.persist_drafts_sync();
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            let active_project = store.shell().active_project_id().get_untracked();
            let active_conversation = store.shell().active_conversation_id().get_untracked();
            let sync_conversation = if active_conversation.is_empty() {
                conversation_id
            } else {
                active_conversation.as_str()
            };
            self.sync_store_from_harness(
                window_id,
                (!active_project.is_empty()).then_some(active_project.as_str()),
                Some(sync_conversation),
                None,
            )?;
        }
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
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        if self.guard_conversation_writable(window_id, cx, &current_conversation)? {
            return Ok(());
        }
        let (project_id, conversation_id) = if current_conversation.is_empty() {
            let (pid, tid) = self.begin_conversation(window_id, &current_project)?;
            (pid, tid)
        } else {
            (current_project, current_conversation)
        };
        let parsed_conversation =
            ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
        let next = !self
            .harness_read()
            .is_conversation_plan_mode(&parsed_conversation);
        self.harness_read()
            .set_conversation_plan_mode(&parsed_conversation, next)?;
        for session in self.windows.values() {
            self.read_permission_of_conversations(session.store);
        }
        self.show_modes_of(&conversation_id);
        let msg = if next {
            "已开启计划模式（只读规划，批准后执行）"
        } else {
            "已关闭计划模式"
        };
        self.sync_store_from_harness(
            window_id,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(&conversation_id),
            None,
        )?;
        self.show_toast(store, "info", msg);
        self.sync_window_toast(window_id, cx)?;
        self.sync_breadcrumb(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn fork_conversation_at_turn(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        at_user_turn_index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let current_conversation = self
            .windows
            .get(&window_id)
            .map(|session| {
                session
                    .store
                    .shell()
                    .active_conversation_id()
                    .get_untracked()
            })
            .unwrap_or_default();
        self.fork_conversation_by_id(window_id, cx, &current_conversation, at_user_turn_index)
    }

    pub fn fork_conversation_by_id(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        at_user_turn_index: Option<usize>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed_conversation_id = conversation_id.trim();
        if trimmed_conversation_id.is_empty() {
            self.show_toast(store, "warning", "当前没有可分叉的会话");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let parsed_conversation =
            ConversationId::new(trimmed_conversation_id).map_err(HarnessError::from)?;
        let forked = self
            .harness_read()
            .fork_conversation(&parsed_conversation, at_user_turn_index)?;
        let project_id = forked.project_id.as_str().to_owned();
        if store.shell().active_tab().get_untracked() != WorkbenchTab::Conversation {
            store.shell().active_tab().set(WorkbenchTab::Conversation);
        }
        self.sync_store_from_harness(
            window_id,
            (!project_id.is_empty()).then_some(project_id.as_str()),
            Some(forked.id.as_str()),
            None,
        )?;
        if self.worktree_needs_check(trimmed_conversation_id) {
            self.tell_fork_leaves_out(window_id, cx, parsed_conversation, forked.title)?;
        } else {
            let forked = super::workplace::forked_message(&forked.title);
            self.show_toast(store, "success", forked);
        }
        self.sync_window_toast(window_id, cx)?;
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
                .timeline()
                .timeline_entries()
                .get_untracked()
                .into_iter()
                .find(|entry| entry.id == row_id)
                .and_then(|entry| entry.user_turn_index)
        });
        self.fork_conversation_at_turn(window_id, cx, at_turn)
    }

    pub fn compact_active_session(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.compact_active_session_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn compact_active_session_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_conversation = store.shell().active_conversation_id().get_untracked();
        if current_conversation.is_empty() {
            self.show_toast(store, "warning", "当前没有可压缩的会话");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        if self.guard_conversation_writable(window_id, cx, &current_conversation)? {
            return Ok(());
        }
        if Self::is_conversation_generating(store, &current_conversation) {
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
            // It waits for the run at work, for which the harness must not be held.
            let executor = self.harness_read().turn_executor();
            let conversation_id_owned = current_conversation.clone();
            std::thread::spawn(move || {
                let res = ConversationId::new(&conversation_id_owned)
                    .map_err(|err| err.to_string())
                    .and_then(|parsed_conversation| {
                        unless_cancelled(
                            executor.compact_conversation_session(&parsed_conversation),
                        )
                    });
                dispatch_ctx.dispatch(
                    ConversationMsg::CompactSessionCompleted {
                        conversation_id: conversation_id_owned,
                        result: res,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let parsed_conversation =
            ConversationId::new(&current_conversation).map_err(HarnessError::from)?;
        let res = unless_cancelled(
            self.harness_read()
                .compact_conversation_session(&parsed_conversation),
        );
        self.handle_compact_session_completed(window_id, cx, &current_conversation, res)
    }

    pub(in crate::app) fn handle_compact_session_completed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        result: Result<Option<ContextCompactionReport>, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let current_project = store.shell().active_project_id().get_untracked();
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        match result {
            Ok(None) => self.show_toast(store, "info", "已停止压缩上下文"),
            Ok(Some(report)) => {
                let msg = if report.compacted {
                    format!(
                        "已压缩上下文：合并 {} 轮历史，保留最近 {} 轮",
                        report.summarized_turns, report.preserved_turns
                    )
                } else {
                    String::from("当前会话上下文较短，暂无需压缩")
                };
                if active_conversation == conversation_id {
                    self.sync_store_from_harness(
                        window_id,
                        (!current_project.is_empty()).then_some(current_project.as_str()),
                        Some(conversation_id),
                        None,
                    )?;
                }
                self.tell_other_windows(window_id, || {
                    WorkplaceMsg::PlaceChanged(conversation_id.to_owned()).into()
                });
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
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if self.guard_conversation_writable(window_id, cx, &active_conversation)? {
            return Ok(());
        }
        let Some(entry) = store
            .conversation()
            .timeline()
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
            .composer()
            .editing_user_turn_index()
            .get_untracked()
            .is_none()
        {
            self.composer.pre_edit_drafts.insert(
                active_conversation,
                (
                    store
                        .conversation()
                        .composer()
                        .draft_prompt()
                        .get_untracked(),
                    store
                        .conversation()
                        .composer()
                        .composer_attachments()
                        .get_untracked(),
                ),
            );
        }
        store
            .conversation()
            .composer()
            .editing_user_turn_index()
            .set(Some(turn_idx));
        store
            .conversation()
            .composer()
            .draft_prompt()
            .set(entry.markdown);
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
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        store
            .conversation()
            .composer()
            .editing_user_turn_index()
            .set(None);
        store
            .conversation()
            .overlays()
            .answer_replacement()
            .set(None);
        let (restored_draft, restored_attachments) = self
            .composer
            .pre_edit_drafts
            .remove(&active_conversation)
            .unwrap_or_else(|| (String::new(), Vec::new()));
        self.set_active_draft_prompt(window_id, cx, restored_draft);
        self.set_active_draft_attachments(window_id, cx, restored_attachments.clone());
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
        let active_conversation_id = session
            .store
            .shell()
            .active_conversation_id()
            .get_untracked();
        if active_conversation_id.is_empty() {
            return Ok(());
        }
        self.stop_conversation_generation(window_id, cx, &active_conversation_id)
    }

    pub fn stop_conversation_generation(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if !self.is_conversation_running(store, conversation_id) {
            return Ok(());
        }
        if let Ok(parsed) = ConversationId::new(conversation_id) {
            self.undoing.stop(conversation_id);
            let _ = self.harness_read().interrupt_conversation(&parsed);
        }
        let mut streams = store.conversation().live().live_streams().get_untracked();
        if let Some(stream) = streams.get_mut(conversation_id) {
            stream.status_label = String::from("正在停止...");
        }
        store.conversation().live().live_streams().set(streams);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn set_conversation_model_override(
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
        let conversation_id = store.shell().active_conversation_id().get_untracked();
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
        if let Some(pid) = cleaned_provider.as_deref() {
            let res = self
                .harness_read()
                .set_default_provider_and_model(pid, cleaned_model.as_deref());
            if let Err(err) = res {
                self.show_toast(store, "danger", err.to_string());
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
            if let Ok(parsed_conversation) = ConversationId::new(&conversation_id) {
                let guard = self.harness_read();
                let _ = guard.set_conversation_provider_override(&parsed_conversation, None);
                let _ = guard.set_conversation_model_override(&parsed_conversation, None);
            }
        } else if cleaned_model.is_none() {
            if let Ok(parsed_conversation) = ConversationId::new(&conversation_id) {
                let guard = self.harness_read();
                let _ = guard.set_conversation_provider_override(&parsed_conversation, None);
                let _ = guard.set_conversation_model_override(&parsed_conversation, None);
            }
        } else if let Ok(parsed_conversation) = ConversationId::new(&conversation_id) {
            let override_res = self
                .harness_read()
                .set_conversation_model_override(&parsed_conversation, cleaned_model.as_deref());
            if let Err(err) = override_res {
                self.show_toast(store, "danger", err.to_string());
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(());
            }
        }
        let active_project = store.shell().active_project_id().get_untracked();
        self.sync_store_from_harness(
            window_id,
            (!active_project.is_empty()).then_some(active_project.as_str()),
            (!conversation_id.is_empty()).then_some(conversation_id.as_str()),
            None,
        )?;
        let toast = match cleaned_model {
            Some(model_name) => format!("已切换默认模型为 {model_name}"),
            None => String::from("已恢复全局默认模型"),
        };
        self.show_toast(store, "info", toast);
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn set_conversation_reasoning_effort(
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
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        {
            let guard = self.harness_read();
            guard.set_default_reasoning_effort(effort)?;
            if let Ok(parsed_conversation) = ConversationId::new(&conversation_id) {
                guard.set_conversation_reasoning_effort(&parsed_conversation, effort)?;
            }
        }
        store
            .conversation()
            .composer()
            .conversation_reasoning_effort()
            .set(normalized.to_owned());
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn retry_timeline_entry(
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
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if Self::is_conversation_generating(store, &conversation_id) {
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
        if conversation_id.is_empty() {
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

        let entries = store
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked();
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
            let wish = ReplacementWish::Retry {
                row_id: row_id.to_owned(),
            };
            let Some(dropped) =
                self.replaceable_answers(window_id, cx, ctx, &conversation_id, target_turn, wish)?
            else {
                return Ok(());
            };
            self.spawn_turn_worker_with_prepare(
                window_id,
                cx,
                ctx,
                conversation_id,
                "正在重试本轮...",
                move |exec, tid| {
                    let prepared = exec.prepare_regenerate_dropping(tid, target_turn, &dropped)?;
                    Ok((prepared.session_id.clone(), prepared))
                },
                |exec, _tid, prepared| exec.run_prepared_turn(prepared),
            )
        } else {
            let parsed_conversation =
                ConversationId::new(&conversation_id).map_err(HarnessError::from)?;
            let exec = self.harness_read().turn_executor();
            let prepared =
                exec.prepare_regenerate_session(&parsed_conversation, Some(target_turn))?;
            let _ = exec.run_prepared_turn(prepared)?;
            let current_project = store.shell().active_project_id().get_untracked();
            self.sync_store_from_harness(
                window_id,
                (!current_project.is_empty()).then_some(current_project.as_str()),
                Some(&conversation_id),
                None,
            )?;
            cx.flush_reactive()?;
            Ok(())
        }
    }

    pub(in crate::app) fn inspect_live_tool(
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
            .git()
            .diff_files()
            .get_untracked()
            .into_iter()
            .map(|f| f.path)
            .chain(
                store
                    .tools()
                    .git()
                    .git_entries()
                    .get_untracked()
                    .into_iter()
                    .map(|e| e.path),
            )
            .find(|p| !p.is_empty() && haystack.contains(p.as_str()))
            .or_else(|| {
                store.tools().files().workspace_files().with(|entries| {
                    entries
                        .iter()
                        .filter(|e| !e.is_dir)
                        .find(|e| !e.path.is_empty() && haystack.contains(e.path.as_str()))
                        .map(|e| e.path.clone())
                })
            });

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
                        store
                            .tools()
                            .files()
                            .workspace_search_query()
                            .set(q.to_owned());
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
}

fn unless_cancelled<T>(result: Result<T, HarnessError>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.is_cancelled() => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}
