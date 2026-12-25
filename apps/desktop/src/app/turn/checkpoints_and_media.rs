use std::collections::BTreeMap;

use lilia_harness::CheckpointRestoreResult;

use super::*;
use crate::store::WorkbenchStore;
use nana_ui::runtime::view::Store;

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
        if Self::is_conversation_generating(store, &active_conversation) {
            self.show_toast(
                store,
                "warning",
                "当前会话正在生成回复，请等待完成或停止后再恢复代码",
            );
            self.sync_window_toast(window_id, cx)?;
            cx.flush_reactive()?;
            return Ok(());
        }
        let fallback_files = store
            .conversation()
            .timeline()
            .checkpoints()
            .get_untracked()
            .into_iter()
            .find(|cp| cp.turn_id == turn_id)
            .map(|cp| cp.files)
            .unwrap_or_default();
        let conv = store.conversation();
        conv.overlays()
            .checkpoint_restore_turn_id()
            .set(turn_id.to_owned());
        conv.overlays()
            .checkpoint_restore_reverted_turns()
            .set(Vec::new());
        conv.overlays()
            .checkpoint_restore_files()
            .set(fallback_files);
        conv.overlays().checkpoint_restore_kept().set(Vec::new());
        conv.overlays()
            .checkpoint_restore_diff_summary()
            .set(String::new());
        conv.overlays()
            .checkpoint_restore_error()
            .set(String::new());
        conv.overlays()
            .checkpoint_restore_rewind_conversation()
            .set(false);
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
            let conversation_id_owned = active_conversation.clone();
            let turn_id_owned = turn_id.to_owned();
            std::thread::spawn(move || {
                let res = preview_conversation_checkpoint_via_harness(
                    &harness,
                    &conversation_id_owned,
                    &turn_id_owned,
                );
                dispatch_ctx.dispatch(
                    ConversationMsg::CodeCheckpointPreviewLoaded {
                        conversation_id: conversation_id_owned,
                        turn_id: turn_id_owned,
                        result: res,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let harness = self.harness_arc();
        let res =
            preview_conversation_checkpoint_via_harness(&harness, &active_conversation, turn_id);
        self.handle_code_checkpoint_preview_loaded(
            window_id,
            cx,
            &active_conversation,
            turn_id,
            res,
        )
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
                    .checkpoint_restore_reverted_turns()
                    .set(preview.reverted_turns);
                conv.overlays()
                    .checkpoint_restore_files()
                    .set(preview.files);
                conv.overlays().checkpoint_restore_kept().set(preview.kept);
                conv.overlays()
                    .checkpoint_restore_diff_summary()
                    .set(preview.diff_summary);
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
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            let conversation_id_owned = active_conversation.clone();
            let turn_id_owned = turn_id.to_owned();
            std::thread::spawn(move || {
                let res = restore_conversation_checkpoint_via_harness(
                    &harness,
                    &conversation_id_owned,
                    &turn_id_owned,
                    rewind_conversation,
                );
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
            rewind_conversation,
        );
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
        _turn_id: &str,
        rewind_conversation: bool,
        result: Result<CheckpointRestoreResult, String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        match result {
            Ok(restored) => {
                let (tone, message) = checkpoint_restored_notice(&restored);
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
            Err(err) => {
                self.show_toast(store, "danger", format!("恢复代码快照失败：{err}"));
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

/// What the dialog shows before a checkpoint is restored.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointPreview {
    pub(crate) reverted_turns: Vec<String>,
    pub(crate) files: Vec<String>,
    /// What cannot go back.
    pub(crate) kept: Vec<String>,
    pub(crate) diff_summary: String,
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
    // By the new name; some files go back by way of other names.
    let mut moved: BTreeMap<String, String> = BTreeMap::new();
    for (from, to) in preview.moves {
        let origin = moved.remove(&from).unwrap_or(from);
        moved.insert(to, origin);
    }
    let mut files: Vec<String> = moved
        .iter()
        .map(|(to, from)| format!("[移回] {from} → {to}"))
        .collect();
    let mut diff_chunks = Vec::new();
    for file in preview.files {
        let action_label = match file.action {
            lilia_harness::CheckpointFileAction::Restore => "恢复",
            lilia_harness::CheckpointFileAction::Remove => "删除",
            lilia_harness::CheckpointFileAction::Unchanged => continue,
        };
        let is_moved_only = file.unified_diff.is_empty()
            && moved
                .iter()
                .any(|(to, from)| *to == file.path || *from == file.path);
        if !is_moved_only {
            files.push(format!("[{action_label}] {}", file.path));
        }
        if !file.unified_diff.trim().is_empty() {
            diff_chunks.push(format!(
                "--- [{}] {}\n{}",
                action_label, file.path, file.unified_diff
            ));
        }
    }
    Ok(CheckpointPreview {
        reverted_turns: preview.reverted_turns,
        files,
        kept: preview.not_undone,
        diff_summary: diff_chunks.join("\n\n"),
    })
}

pub(super) fn restore_conversation_checkpoint_via_harness(
    harness: &std::sync::Arc<std::sync::RwLock<lilia_harness::LiliaHarnessRuntime>>,
    conversation_id: &str,
    turn_id: &str,
    rewind_conversation: bool,
) -> Result<CheckpointRestoreResult, String> {
    let parsed_conversation =
        ConversationId::new(conversation_id).map_err(|err| err.to_string())?;
    let guard = harness.read().unwrap_or_else(|e| e.into_inner());
    guard
        .restore_conversation_checkpoint_with_options(
            &parsed_conversation,
            turn_id,
            rewind_conversation,
        )
        .map_err(|err| err.to_string())
}

/// Tone and text of the message after a checkpoint was restored.
fn checkpoint_restored_notice(restored: &CheckpointRestoreResult) -> (&'static str, String) {
    const SHOWN_NAMES: usize = 3;
    let restored_count = restored.restored_files.len();
    let removed_count = restored.removed_files.len();
    let counts = if removed_count > 0 {
        format!("还原 {restored_count} 个文件，移除 {removed_count} 个文件")
    } else {
        format!("还原 {restored_count} 个文件")
    };
    let is_unchanged = restored_count + removed_count == 0;
    let kept = &restored.not_undone;
    if kept.is_empty() {
        return if is_unchanged {
            ("info", String::from("没有需要还原的改动"))
        } else {
            ("success", format!("已恢复代码快照（{counts}）"))
        };
    }
    let mut message = if is_unchanged {
        String::from("没有还原任何文件。")
    } else {
        format!("只恢复了一部分代码（{counts}）。")
    };
    let names = kept[..kept.len().min(SHOWN_NAMES)].join("、");
    message.push_str(&format!("以下内容未能还原：{names}"));
    if kept.len() > SHOWN_NAMES {
        message.push_str(&format!(" 等 {} 项", kept.len()));
    }
    if restored.rewind_skipped {
        message.push_str("。对话没有回退");
    }
    ("warning", message)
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
