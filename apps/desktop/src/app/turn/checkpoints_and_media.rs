use lilia_harness::{CheckpointRestoreResult, RestoreAnyway, RestoreChoice};

use super::undos::named_paths;
use super::*;
use crate::messages::RestoreFailure;
use crate::store::{CheckpointPreview, WorkbenchStore, active_modal_untracked, is_about};
use nana_ui::runtime::view::Store;

/// Why nothing was restored.
pub(crate) const OUTDATED: &str = "有文件在你选择之后又有了改动，还没有还原任何文件";

impl LiliaDesktopApp {
    pub(in crate::app) fn request_restore_code_checkpoint(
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
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if active_conversation.is_empty() {
            return Ok(());
        }
        if self.is_conversation_running(store, &active_conversation) {
            self.show_toast(
                store,
                "warning",
                "当前会话正在生成回复，请等待完成或停止后再还原",
            );
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let overlays = store.conversation().overlays();
        overlays
            .checkpoint_restore_turn_id()
            .set(turn_id.to_owned());
        overlays.checkpoint_restore_rewind_conversation().set(false);
        overlays.checkpoint_restore_anyway().set(Vec::new());
        overlays.checkpoint_restore_is_outdated().set(false);
        self.show_checkpoint_preview(window_id, cx, context)
    }

    /// Opens the dialog and finds out what restoring the chosen turn would do. What the user has
    /// chosen there stays.
    fn show_checkpoint_preview(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        let conv = store.conversation();
        let turn_id = conv.overlays().checkpoint_restore_turn_id().get_untracked();
        conv.overlays()
            .checkpoint_restore_preview()
            .set(CheckpointPreview::default());
        conv.overlays()
            .checkpoint_restore_error()
            .set(String::new());
        conv.overlays().checkpoint_restore_loading().set(true);
        conv.overlays().checkpoint_restore_open().set(true);
        let shell = session.shell;
        let dialog = session.checkpoint_restore_dialog;
        cx.flush_reactive()?;
        if let Some(overlay_id) = cx.read(shell, |s| s.overlay)? {
            let _ = cx.activate_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id), dialog);
        }
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            std::thread::spawn(move || {
                let res = preview_conversation_checkpoint_via_harness(
                    &harness,
                    &active_conversation,
                    &turn_id,
                );
                dispatch_ctx.dispatch(
                    ConversationMsg::CodeCheckpointPreviewLoaded {
                        conversation_id: active_conversation,
                        turn_id,
                        result: res,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let harness = self.harness_arc();
        let res =
            preview_conversation_checkpoint_via_harness(&harness, &active_conversation, &turn_id);
        self.handle_code_checkpoint_preview_loaded(
            window_id,
            cx,
            &active_conversation,
            &turn_id,
            res,
        )
    }

    pub(super) fn set_restore_anyway(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        anyway: bool,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let overlays = session.store.conversation().overlays();
        let preview = overlays.checkpoint_restore_preview().get_untracked();
        overlays.checkpoint_restore_anyway().update(|wanted| {
            wanted.retain(|wanted| wanted.path != path);
            let kept = preview.kept.into_iter().find(|kept| kept.path == path);
            wanted.extend(kept.filter(|_| anyway).map(|kept| RestoreAnyway {
                path: kept.path,
                digest: kept.digest,
            }));
        });
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn handle_code_checkpoint_preview_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        conversation_id: &str,
        turn_id: &str,
        result: Result<CheckpointPreview, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_conversation_id().get_untracked() != conversation_id
            || store
                .conversation()
                .overlays()
                .checkpoint_restore_turn_id()
                .get_untracked()
                != turn_id
        {
            return Ok(());
        }
        let conv = store.conversation();
        conv.overlays().checkpoint_restore_loading().set(false);
        match result {
            Ok(preview) => {
                conv.overlays()
                    .checkpoint_restore_anyway()
                    .update(|anyway| {
                        anyway.retain(|wanted| {
                            preview.kept.iter().any(|kept| is_about(wanted, kept))
                        });
                    });
                conv.overlays().checkpoint_restore_preview().set(preview);
            }
            Err(err) => conv.overlays().checkpoint_restore_error().set(err),
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn close_checkpoint_restore_dialog(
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

    pub(in crate::app) fn mark_checkpoint_restore_dialog_closed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        if conv.overlays().checkpoint_restore_open().get_untracked() {
            conv.overlays().checkpoint_restore_open().set(false);
        }
        conv.overlays().checkpoint_restore_loading().set(false);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn confirm_restore_code_checkpoint(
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
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if active_conversation.is_empty() {
            return Ok(());
        }
        let Some(undoing) = self.begin_undoing(window_id, cx, &active_conversation)? else {
            return Ok(());
        };
        let overlays = store.conversation().overlays();
        let is_shown = overlays.checkpoint_restore_turn_id().get_untracked() == turn_id;
        let (preview, anyway) = if is_shown {
            (
                overlays.checkpoint_restore_preview().get_untracked(),
                overlays.checkpoint_restore_anyway().get_untracked(),
            )
        } else {
            Default::default()
        };
        let rewind_conversation = rewind_conversation && preview.can_rewind();
        let choice = RestoreChoice {
            rewind_conversation,
            staying: preview.staying(&anyway),
            anyway,
        };
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            let conversation_id_owned = active_conversation.clone();
            let turn_id_owned = turn_id.to_owned();
            dispatch_ctx
                .dispatch(ConversationMsg::UndosChanged(conversation_id_owned.clone()).into());
            std::thread::spawn(move || {
                let res = restore_conversation_checkpoint_via_harness(
                    &harness,
                    &conversation_id_owned,
                    &turn_id_owned,
                    &choice,
                );
                drop(undoing);
                let changed = ConversationMsg::UndosChanged(conversation_id_owned.clone());
                dispatch_ctx.dispatch(changed.into());
                dispatch_ctx.dispatch(
                    ConversationMsg::CodeCheckpointRestored {
                        conversation_id: conversation_id_owned,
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
        let res = restore_conversation_checkpoint_via_harness(
            &harness,
            &active_conversation,
            turn_id,
            &choice,
        );
        drop(undoing);
        self.sync_undos(window_id, cx, &active_conversation)?;
        self.handle_code_checkpoint_restored(
            window_id,
            cx,
            context,
            &active_conversation,
            turn_id,
            rewind_conversation,
            res,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn handle_code_checkpoint_restored(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        conversation_id: &str,
        turn_id: &str,
        rewind_conversation: bool,
        result: Result<CheckpointRestoreResult, RestoreFailure>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        match result {
            Ok(restored) => {
                let (tone, message) = checkpoint_restored_notice(&restored, rewind_conversation);
                self.show_toast(store, tone, message);
                if rewind_conversation && !restored.rewind_skipped {
                    let active_project = store.shell().active_project_id().get_untracked();
                    self.sync_store_from_harness(
                        window_id,
                        (!active_project.is_empty()).then_some(active_project.as_str()),
                        Some(conversation_id),
                        None,
                    )?;
                }
                self.refresh_diff_with_ctx(window_id, cx, context)?;
                self.refresh_workspace_files_with_ctx(window_id, cx, context)?;
            }
            Err(RestoreFailure::Outdated) => {
                let overlays = store.conversation().overlays();
                let is_still_wanted = store.shell().active_conversation_id().get_untracked()
                    == conversation_id
                    && overlays.checkpoint_restore_turn_id().get_untracked() == turn_id
                    && active_modal_untracked(store).is_none();
                if is_still_wanted {
                    overlays.checkpoint_restore_is_outdated().set(true);
                    return self.show_checkpoint_preview(window_id, cx, context);
                }
                self.show_toast(store, "warning", format!("{OUTDATED}。"));
            }
            Err(RestoreFailure::Other(err)) => {
                self.show_toast(store, "danger", format!("还原失败：{err}"));
            }
        }
        self.sync_window_toast(window_id, cx)?;
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn copy_markdown_code(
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

    pub(in crate::app) fn open_conversation_search(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conv = store.conversation();
        conv.timeline().search_open().set(true);
        let query = conv.timeline().search_query().get_untracked();
        let entries = conv.timeline().timeline_entries().get_untracked();
        let matches = search_matches_for_entries(&entries, &query);
        conv.timeline().search_match_ids().set(matches);
        conv.timeline().search_active_index().set(0);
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

    pub(in crate::app) fn close_conversation_search(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        conv.timeline().search_open().set(false);
        conv.timeline().search_match_ids().set(Vec::new());
        conv.timeline().search_active_index().set(0);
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

    pub(in crate::app) fn set_conversation_search_query(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        query: String,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        let entries = conv.timeline().timeline_entries().get_untracked();
        let matches = search_matches_for_entries(&entries, &query);
        conv.timeline().search_query().set(query);
        conv.timeline().search_match_ids().set(matches);
        conv.timeline().search_active_index().set(0);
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

    pub(in crate::app) fn step_conversation_search_match(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        delta: isize,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        let count = conv.timeline().search_match_ids().get_untracked().len();
        if count == 0 {
            return Ok(());
        }
        let current = conv.timeline().search_active_index().get_untracked() % count;
        let next = ((current as isize + delta).rem_euclid(count as isize)) as usize;
        conv.timeline().search_active_index().set(next);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn schedule_attachment_thumbnails(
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
            .composer()
            .composer_attachment_slots()
            .get_untracked();
        let mut to_decode = Vec::new();
        for row in rows {
            if !row.is_image || row.stored_path.trim().is_empty() {
                continue;
            }
            let cache_key = format!("att::{}", row.stored_path);
            if let Some(entry) = self.media.uploaded_image_slots.get(&cache_key) {
                slots.insert(row.stored_path.clone(), entry.clone());
                continue;
            }
            if !self.media.pending_image_decodes.contains(&cache_key) {
                self.media.pending_image_decodes.insert(cache_key);
                to_decode.push(row.stored_path.clone());
            }
        }
        store
            .conversation()
            .composer()
            .composer_attachment_slots()
            .set(slots);
        if to_decode.is_empty() {
            return;
        }
        let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) else {
            for path in to_decode {
                self.media
                    .pending_image_decodes
                    .remove(&format!("att::{path}"));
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

    pub(in crate::app) fn handle_attachment_thumbnails_decoded(
        &mut self,
        _window_id: WindowId,
        cx: &mut AppContext,
        items: Vec<(String, u32, u32, Vec<u8>)>,
    ) -> Result<(), DesktopError> {
        let mut updated = Vec::new();
        for (path, width, height, rgba) in items {
            let cache_key = format!("att::{path}");
            self.media.pending_image_decodes.remove(&cache_key);
            if width == 0 || height == 0 || rgba.is_empty() {
                continue;
            }
            let seq = self
                .next_markdown_texture_seq
                .fetch_add(1, Ordering::Relaxed);
            let slot = format!("attachment-thumb-{seq}");
            let _ = self.upload_rgba8_to_all_windows(&slot, width, height, &rgba);
            let entry = (slot, width, height);
            self.media
                .uploaded_image_slots
                .insert(cache_key, entry.clone());
            updated.push((path, entry));
        }
        if !updated.is_empty() {
            for session in self.windows.values() {
                let store = session.store;
                let attachments = store
                    .conversation()
                    .composer()
                    .composer_attachments()
                    .get_untracked();
                let mut slots = store
                    .conversation()
                    .composer()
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
                    store
                        .conversation()
                        .composer()
                        .composer_attachment_slots()
                        .set(slots);
                }
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn schedule_inline_markdown_images(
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
            .timeline()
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
                if let Some(entry) = self.media.uploaded_image_slots.get(&cache_key) {
                    resolved_map.entry(src).or_insert_with(|| entry.clone());
                    continue;
                }
                if self.media.pending_image_decodes.contains(&cache_key) {
                    continue;
                }
                if let Some(path) = self.resolve_local_image_path(store, &src) {
                    self.media.pending_image_decodes.insert(cache_key);
                    jobs.push((src, path));
                }
            }
        }
        store
            .conversation()
            .timeline()
            .inline_markdown_images()
            .set(resolved_map);
        if jobs.is_empty() {
            return;
        }
        let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) else {
            for (src, _) in jobs {
                self.media
                    .pending_image_decodes
                    .remove(&format!("md::{src}"));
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

    pub(in crate::app) fn handle_inline_images_decoded(
        &mut self,
        _window_id: WindowId,
        cx: &mut AppContext,
        items: Vec<(String, u32, u32, Vec<u8>)>,
    ) -> Result<(), DesktopError> {
        let mut updated = Vec::new();
        for (source, width, height, rgba) in items {
            let cache_key = format!("md::{source}");
            self.media.pending_image_decodes.remove(&cache_key);
            if width == 0 || height == 0 || rgba.is_empty() {
                continue;
            }
            let seq = self
                .next_markdown_texture_seq
                .fetch_add(1, Ordering::Relaxed);
            let slot = format!("inline-md-image-{seq}");
            let _ = self.upload_rgba8_to_all_windows(&slot, width, height, &rgba);
            let entry = (slot, width, height);
            self.media
                .uploaded_image_slots
                .insert(cache_key, entry.clone());
            updated.push((source, entry));
        }
        if !updated.is_empty() {
            for session in self.windows.values() {
                let store = session.store;
                let mut map = store
                    .conversation()
                    .timeline()
                    .inline_markdown_images()
                    .get_untracked();
                for (source, entry) in &updated {
                    map.insert(source.clone(), entry.clone());
                }
                store
                    .conversation()
                    .timeline()
                    .inline_markdown_images()
                    .set(map);
            }
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn export_conversation_markdown(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let conversation_id = store.shell().active_conversation_id().get_untracked();
        if conversation_id.is_empty() {
            self.show_toast(store, "warning", "当前没有可导出的会话");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let entries = store
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked();
        if entries.is_empty() {
            self.show_toast(store, "warning", "当前会话暂无消息可导出");
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let title = store
            .shell()
            .conversations()
            .get_untracked()
            .into_iter()
            .find(|t| t.id == conversation_id)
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
            format!("conversation-{conversation_id}.md")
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

    pub(in crate::app) fn open_artifact_in_browser(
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

    pub(in crate::app) fn open_artifact_preview(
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
        conv.overlays()
            .artifact_preview_title()
            .set(title.to_owned());
        conv.overlays().artifact_preview_kind().set(kind.to_owned());
        conv.overlays()
            .artifact_preview_source()
            .set(source.to_owned());
        conv.overlays().artifact_preview_open().set(true);
        let dialog = session.artifact_preview_dialog;
        if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let _ = cx.activate_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id), dialog);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn close_artifact_preview(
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

    pub(in crate::app) fn mark_artifact_preview_closed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        if conv.overlays().artifact_preview_open().get_untracked() {
            conv.overlays().artifact_preview_open().set(false);
            cx.flush_reactive()?;
        }
        Ok(())
    }
}

pub(crate) fn search_matches_for_entries(
    entries: &[crate::timeline::TimelineEntryRow],
    query: &str,
) -> Vec<String> {
    let Some(query) = lilia_harness::TextQuery::new(query) else {
        return Vec::new();
    };
    // Messages do not show their title.
    let in_heading = |entry: &crate::timeline::TimelineEntryRow| {
        entry.is_step() && (query.matches(&entry.title) || query.matches(&entry.detail))
    };
    entries
        .iter()
        .filter(|entry| query.matches(&entry.markdown) || in_heading(entry))
        .map(|entry| entry.id.clone())
        .collect()
}

/// Searches the entries that are about to be shown. The match the user is at stays, wherever it
/// is now.
pub(crate) fn refresh_search_matches(
    store: Store<WorkbenchStore>,
    entries: &[crate::timeline::TimelineEntryRow],
) {
    let timeline = store.conversation().timeline();
    if !timeline.search_open().get_untracked() {
        return;
    }
    let matches = search_matches_for_entries(entries, &timeline.search_query().get_untracked());
    let before = timeline.search_match_ids().get_untracked();
    if matches == before {
        return;
    }
    let current = before.get(timeline.search_active_index().get_untracked());
    let at = matches.iter().position(|id| Some(id) == current);
    timeline.search_match_ids().set(matches);
    timeline.search_active_index().set(at.unwrap_or(0));
}

pub(crate) fn decode_image_rgba8_bytes(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let img =
        image::load_from_memory(bytes).map_err(|err| format!("decode image failed: {err}"))?;
    let rgba = img.to_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw()))
}

pub(super) fn decode_image_thumbnail_rgba8(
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

pub(super) fn preview_conversation_checkpoint_via_harness(
    harness: &std::sync::Arc<std::sync::RwLock<lilia_harness::LiliaHarnessRuntime>>,
    conversation_id: &str,
    turn_id: &str,
) -> Result<CheckpointPreview, String> {
    let parsed_conversation =
        ConversationId::new(conversation_id).map_err(|err| err.to_string())?;
    let guard = harness.read().unwrap_or_else(|e| e.into_inner());
    let preview = guard
        .preview_conversation_checkpoint_restore(&parsed_conversation, turn_id)
        .map_err(|err| err.to_string())?;
    Ok(CheckpointPreview {
        answers: preview.reverted_turns.len(),
        not_restorable: preview.not_restorable(),
        changes: preview.changes,
        kept: preview.kept,
        changed_later: preview.changed_later,
    })
}

pub(super) fn restore_conversation_checkpoint_via_harness(
    harness: &std::sync::Arc<std::sync::RwLock<lilia_harness::LiliaHarnessRuntime>>,
    conversation_id: &str,
    turn_id: &str,
    choice: &RestoreChoice,
) -> Result<CheckpointRestoreResult, RestoreFailure> {
    let failure = |err: HarnessError| match err {
        HarnessError::RestoreOutdated(_) => RestoreFailure::Outdated,
        err => RestoreFailure::Other(err.to_string()),
    };
    let conversation = ConversationId::new(conversation_id).map_err(|err| failure(err.into()))?;
    let guard = harness.read().unwrap_or_else(|e| e.into_inner());
    guard
        .restore_conversation_checkpoint_anyway(&conversation, turn_id, choice)
        .map_err(failure)
}

/// Tone and text of the message after a checkpoint was restored.
fn checkpoint_restored_notice(
    restored: &CheckpointRestoreResult,
    rewind_conversation: bool,
) -> (&'static str, String) {
    let is_unchanged = restored.affected_files.is_empty();
    if let Some(lost) = named_paths(&restored.later_lost) {
        let mut rest = restored.clone();
        rest.not_undone
            .retain(|path| !restored.later_lost.contains(path));
        rest.later_lost.clear();
        let (_, message) = checkpoint_restored_notice(&rest, rewind_conversation);
        return (
            "warning",
            format!("{message}。这些文件后来写入的内容没有找回：{lost}"),
        );
    }
    let Some(left) = named_paths(&restored.not_undone) else {
        return if is_unchanged && rewind_conversation {
            ("success", String::from("已回退对话"))
        } else if is_unchanged {
            ("info", String::from("没有需要还原的改动"))
        } else {
            ("success", String::from("已还原改动"))
        };
    };
    let is_kept = |path: &String| restored.kept.iter().any(|kept| kept.names.contains(path));
    if !restored.rewind_skipped && restored.not_undone.iter().all(is_kept) {
        return if !is_unchanged {
            ("success", format!("已还原改动，保留 {left}"))
        } else if rewind_conversation {
            ("success", format!("已回退对话，保留 {left}"))
        } else {
            ("info", format!("没有还原任何文件，保留 {left}"))
        };
    }
    let mut message = if is_unchanged {
        format!("没有还原任何文件。以下内容保持现状：{left}")
    } else {
        format!("只还原了一部分。以下内容保持现状：{left}")
    };
    if restored.rewind_skipped {
        message.push_str("。对话没有回退");
    }
    ("warning", message)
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
