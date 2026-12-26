use super::*;

impl LiliaDesktopApp {
    pub fn timeline_toggle_expand(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        row_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if !self.composer.expanded_timeline_ids.remove(row_id) {
            self.composer
                .expanded_timeline_ids
                .insert(row_id.to_owned());
        }
        let store = session.store;
        let active_conversation_id = store.shell().active_conversation_id().get_untracked();
        let mut reprojected = false;
        if !active_conversation_id.is_empty()
            && let Ok(conversation_id) = ConversationId::new(&active_conversation_id)
            && let (Ok(messages), Ok(trajectory)) = {
                let guard = self.harness_read();
                (
                    guard.conversation_messages(&conversation_id),
                    guard.conversation_trajectory(&conversation_id),
                )
            }
        {
            reprojected = self.project_timeline(store, &messages, &trajectory);
        }
        if !reprojected {
            let mut entries = store
                .conversation()
                .timeline()
                .timeline_entries()
                .get_untracked();
            for entry in &mut entries {
                if entry.id == row_id && entry.can_expand {
                    entry.expanded = self.composer.expanded_timeline_ids.contains(row_id);
                }
            }
            store
                .conversation()
                .timeline()
                .timeline_entries()
                .set(entries);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    /// Shows the conversation with the rows that are expanded now. Returns whether there was
    /// something to show.
    pub(in crate::app) fn project_timeline(
        &self,
        store: Store<WorkbenchStore>,
        messages: &[lilia_harness::AgentMessage],
        trajectory: &LiliaTrajectoryView,
    ) -> bool {
        let timeline = store.conversation().timeline();
        let expanded = &self.composer.expanded_timeline_ids;
        let mut next = timeline_entries_from_harness(messages, Some(trajectory), expanded);
        let checkpoints: Vec<(String, usize)> = timeline.checkpoints().with(|checkpoints| {
            let checkpoints = checkpoints.iter();
            checkpoints
                .map(|cp| (cp.turn_id.clone(), cp.files.len()))
                .collect()
        });
        attach_checkpoints_to_timeline(&mut next, &checkpoints);
        let shown = timeline.timeline_entries();
        if next.is_empty() && !shown.with(Vec::is_empty) {
            return false;
        }
        if shown.with(|shown| *shown != next) {
            shown.set(next);
        }
        true
    }

    pub fn timeline_quote(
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
        let body = entry.quote_text();
        self.quote_in_draft(window_id, cx, &body)
    }

    pub(in crate::app) fn quote_in_draft(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        text: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let quoted = trimmed
            .lines()
            .map(|line| format!("> {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let existing = store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked();
        let next = if existing.trim().is_empty() {
            format!("{quoted}\n\n")
        } else if existing.ends_with('\n') {
            format!("{existing}\n{quoted}\n\n")
        } else {
            format!("{existing}\n\n{quoted}\n\n")
        };
        self.set_active_draft_prompt(window_id, cx, next);
        self.tell_quoted(window_id, cx, store)
    }

    pub(in crate::app) fn tell_quoted(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        store: Store<WorkbenchStore>,
    ) -> Result<(), DesktopError> {
        self.show_toast(store, "info", "已引用到输入框");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        self.focus_composer(window_id, cx);
        Ok(())
    }

    pub fn timeline_copy(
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
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };
        let text = entry.copy_text();
        if !text.trim().is_empty() {
            let _ = crate::clipboard::write_text(&text);
        }
        self.show_toast(store, "info", "已复制到剪贴板");
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn timeline_inspect(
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
            .conversation()
            .timeline()
            .timeline_entries()
            .get_untracked()
            .into_iter()
            .find(|item| item.id == row_id)
        else {
            return Ok(());
        };

        let target_tab = entry
            .inspect_target_tab()
            .unwrap_or(WorkbenchTab::Conversation);
        let haystack = format!("{} {} {}", entry.title, entry.detail, entry.markdown);
        let focus_id = match entry.role() {
            TimelineRole::Step(StepKind::Edit | StepKind::FileChange | StepKind::Read) => store
                .tools()
                .git()
                .diff_files()
                .get_untracked()
                .into_iter()
                .map(|file| file.path)
                .chain(
                    store
                        .tools()
                        .git()
                        .git_entries()
                        .get_untracked()
                        .into_iter()
                        .map(|entry| entry.path),
                )
                .find(|path| !path.is_empty() && haystack.contains(path.as_str()))
                .or_else(|| {
                    store.tools().files().workspace_files().with(|entries| {
                        entries
                            .iter()
                            .filter(|entry| !entry.is_dir)
                            .find(|entry| {
                                !entry.path.is_empty() && haystack.contains(entry.path.as_str())
                            })
                            .map(|entry| entry.path.clone())
                    })
                }),
            TimelineRole::Step(StepKind::Search) => {
                let query_or_file = store.tools().files().workspace_files().with(|entries| {
                    entries
                        .iter()
                        .filter(|entry| !entry.is_dir)
                        .find(|entry| {
                            !entry.path.is_empty() && haystack.contains(entry.path.as_str())
                        })
                        .map(|entry| entry.path.clone())
                });
                if query_or_file.is_none() {
                    let candidate_query = entry.detail.trim();
                    if !candidate_query.is_empty() {
                        store
                            .tools()
                            .files()
                            .workspace_search_query()
                            .set(candidate_query.to_owned());
                    }
                }
                query_or_file
            }
            TimelineRole::Step(StepKind::Run) => {
                let records = store.tools().terminal().terminal_records().get_untracked();
                records
                    .iter()
                    .find(|record| {
                        !record.call_summary.is_empty()
                            && (haystack.contains(record.call_summary.as_str())
                                || record.call_summary.contains(entry.detail.trim()))
                    })
                    .or_else(|| records.last())
                    .map(|record| record.id.clone())
            }
            TimelineRole::Step(StepKind::Agent) => {
                let subagents = store.tools().subagents().subagents().get_untracked();
                subagents
                    .iter()
                    .find(|node| {
                        !node.subagent_id.is_empty() && haystack.contains(node.subagent_id.as_str())
                    })
                    .or_else(|| subagents.last())
                    .map(|node| node.subagent_id.clone())
            }
            TimelineRole::Step(StepKind::Web) => {
                let tabs = store.tools().browser().browser_tabs().get_untracked();
                tabs.iter()
                    .find(|tab| {
                        (!tab.safe_url.is_empty() && haystack.contains(tab.safe_url.as_str()))
                            || (!tab.title.is_empty() && haystack.contains(tab.title.as_str()))
                    })
                    .or_else(|| tabs.first())
                    .map(|tab| tab.tab_id.clone())
            }
            _ => None,
        };

        if entry.role() == TimelineRole::Step(StepKind::Read)
            && let Some(ref rel_path) = focus_id
        {
            self.open_activity_detail(window_id, cx, WorkbenchTab::Files, Some(rel_path.clone()))?;
            return self.select_workspace_file_with_ctx(window_id, cx, None, rel_path);
        }
        if entry.role() == TimelineRole::Step(StepKind::Search) && focus_id.is_none() {
            store
                .tools()
                .files()
                .files_sidebar_mode()
                .set(String::from("search"));
        }

        self.open_activity_detail(window_id, cx, target_tab, focus_id)
    }

    pub(in crate::app) fn activate_markdown_link(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        raw_url: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
        {
            if let Err(err) = lilia_platform::launcher::open_external(trimmed) {
                self.show_toast(store, "warning", format!("无法打开外部链接：{err}"));
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
            }
            return Ok(());
        }

        // Try resolving as a local workspace file path (strip optional `file://` and parse `#L..` / `:line[:col]`).
        if let Ok(Some(workspace_root)) = self.active_workspace_root(store)
            && let Some((rel_path, line_opt, col_opt)) =
                resolve_workspace_link_path(&workspace_root, trimmed)
        {
            self.open_activity_detail(window_id, cx, WorkbenchTab::Files, None)?;
            if let Some(line) = line_opt {
                return self.open_workspace_file_at_with_ctx(
                    window_id,
                    cx,
                    context,
                    &rel_path,
                    line,
                    col_opt.unwrap_or(1),
                );
            }
            self.select_workspace_file_with_ctx(window_id, cx, context, &rel_path)?;
            return Ok(());
        }

        self.show_toast(store, "info", format!("无法打开链接：{trimmed}"));
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub(in crate::app) fn open_markdown_image_lightbox(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        source: &str,
        alt: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let trimmed = source.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let _ = lilia_platform::launcher::open_external(trimmed);
            return Ok(());
        }

        let resolved_path = self.resolve_local_image_path(store, trimmed);
        let Some(path) = resolved_path else {
            self.show_toast(store, "warning", format!("找不到本地图片：{trimmed}"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        };
        let title = if !alt.trim().is_empty() {
            alt.trim().to_owned()
        } else {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("图片预览")
                .to_owned()
        };

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                if let Ok(bytes) = std::fs::read(&path)
                    && let Ok((width, height, rgba)) =
                        crate::app::turn::decode_image_rgba8_bytes(&bytes)
                {
                    dispatch_ctx.dispatch(
                        ConversationMsg::MarkdownImageLightboxReady {
                            title,
                            width,
                            height,
                            rgba,
                        }
                        .into(),
                    );
                }
            });
            return Ok(());
        }

        let Ok(bytes) = std::fs::read(&path) else {
            self.show_toast(
                store,
                "warning",
                format!("读取图片失败：{}", path.display()),
            );
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        };
        let Ok((width, height, rgba)) = crate::app::turn::decode_image_rgba8_bytes(&bytes) else {
            self.show_toast(
                store,
                "info",
                "无法解码该图片格式（支持 PNG / JPEG / WebP / GIF）",
            );
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        };
        self.finish_open_markdown_image_lightbox(window_id, cx, title, width, height, &rgba)
    }

    pub(in crate::app) fn finish_open_markdown_image_lightbox(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        title: String,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), DesktopError> {
        let seq = self
            .next_markdown_texture_seq
            .fetch_add(1, Ordering::Relaxed);
        let slot = format!("markdown-image-{seq}");
        let _ = self.upload_rgba8_to_all_windows(&slot, width, height, rgba);

        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        store
            .conversation()
            .overlays()
            .markdown_lightbox_mermaid()
            .set(String::new());
        store
            .conversation()
            .overlays()
            .markdown_lightbox_slot()
            .set(slot);
        store
            .conversation()
            .overlays()
            .markdown_lightbox_size()
            .set(Some((width, height)));
        store
            .conversation()
            .overlays()
            .markdown_lightbox_title()
            .set(title);
        store
            .conversation()
            .overlays()
            .markdown_lightbox_open()
            .set(true);
        let shell = session.shell;
        let viewer = session.markdown_image_viewer;
        cx.flush_reactive()?;
        if let Some(overlay_id) = cx.read(shell, |s| s.overlay)? {
            let _ = cx.activate_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id), viewer);
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn open_markdown_diagram_lightbox(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        source: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if source.trim().is_empty() {
            return Ok(());
        }
        store
            .conversation()
            .overlays()
            .markdown_lightbox_slot()
            .set(String::new());
        store
            .conversation()
            .overlays()
            .markdown_lightbox_size()
            .set(None);
        store
            .conversation()
            .overlays()
            .markdown_lightbox_title()
            .set(String::from("图表预览"));
        store
            .conversation()
            .overlays()
            .markdown_lightbox_mermaid()
            .set(source.to_owned());
        store
            .conversation()
            .overlays()
            .markdown_lightbox_open()
            .set(true);
        let shell = session.shell;
        let diagram_dialog = session.markdown_diagram_dialog;
        cx.flush_reactive()?;
        if let Some(overlay_id) = cx.read(shell, |s| s.overlay)? {
            let _ = cx.activate_overlay(
                Entity::<OverlayHost>::from_stable_id(overlay_id),
                diagram_dialog,
            );
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn close_markdown_lightbox(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let viewer_id = session.markdown_image_viewer.stable_id();
        let diagram_id = session.markdown_diagram_dialog.stable_id();
        if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(viewer_id) || active == Some(diagram_id) {
                let _ = cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id));
            }
        }
        self.mark_markdown_lightbox_closed(window_id, cx)
    }

    pub(in crate::app) fn mark_markdown_lightbox_closed(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let conv = session.store.conversation();
        if conv.overlays().markdown_lightbox_open().get_untracked() {
            conv.overlays().markdown_lightbox_open().set(false);
        }
        if !conv
            .overlays()
            .markdown_lightbox_mermaid()
            .get_untracked()
            .is_empty()
        {
            conv.overlays()
                .markdown_lightbox_mermaid()
                .set(String::new());
        }
        if !conv
            .overlays()
            .markdown_lightbox_slot()
            .get_untracked()
            .is_empty()
        {
            conv.overlays().markdown_lightbox_slot().set(String::new());
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(in crate::app) fn resolve_local_image_path(
        &self,
        store: Store<WorkbenchStore>,
        raw_source: &str,
    ) -> Option<PathBuf> {
        let cleaned = strip_file_uri_prefix(raw_source);
        if let Ok(Some(workspace_root)) = self.active_workspace_root(store)
            && let Ok(sandbox) = WorkspaceSandbox::new(&workspace_root)
            && let Ok(resolved) = sandbox.resolve_existing(&cleaned)
            && resolved.is_file()
        {
            return Some(resolved);
        }
        let attachments_root = crate::composer::attachments_dir(self.harness_read().paths().home());
        if let Ok(sandbox) = WorkspaceSandbox::new(&attachments_root) {
            if let Ok(resolved) = sandbox.resolve_existing(&cleaned)
                && resolved.is_file()
            {
                return Some(resolved);
            }
            if let Some(name) = Path::new(&cleaned).file_name().and_then(|n| n.to_str())
                && let Ok(resolved) = sandbox.resolve_existing(name)
                && resolved.is_file()
            {
                return Some(resolved);
            }
        }
        None
    }
}

pub(super) fn strip_file_uri_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file:///") {
        // On Windows, `file:///C:/foo` -> `C:/foo`. On Unix, `/path` needs leading `/`.
        #[cfg(windows)]
        {
            rest.to_owned()
        }
        #[cfg(not(windows))]
        {
            format!("/{rest}")
        }
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        rest.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(super) fn resolve_workspace_link_path(
    workspace_root: &Path,
    raw: &str,
) -> Option<(String, Option<u32>, Option<u32>)> {
    let without_uri = strip_file_uri_prefix(raw);
    let (without_fragment, fragment) = match without_uri.split_once('#') {
        Some((head, frag)) => (head.trim(), Some(frag.trim())),
        None => (without_uri.trim(), None),
    };
    if without_fragment.is_empty() {
        return None;
    }
    let (candidate, mut line_col) = split_trailing_line_col(without_fragment);
    if line_col.0.is_none()
        && let Some(frag) = fragment
    {
        line_col = parse_line_col_fragment(frag);
    }
    let sandbox = WorkspaceSandbox::new(workspace_root).ok()?;
    let resolved = if Path::new(candidate).is_absolute() {
        let canon = std::fs::canonicalize(candidate).ok()?;
        let rel = canon.strip_prefix(sandbox.root()).ok()?;
        sandbox.resolve_existing(rel.to_str()?).ok()?
    } else {
        sandbox.resolve_existing(candidate).ok()?
    };
    if !resolved.is_file() {
        return None;
    }
    let rel = resolved.strip_prefix(sandbox.root()).ok()?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    (!rel_str.is_empty()).then_some((rel_str, line_col.0, line_col.1))
}

pub(super) fn split_trailing_line_col(path: &str) -> (&str, (Option<u32>, Option<u32>)) {
    let mut cur = path;
    let mut numbers: Vec<u32> = Vec::new();
    for _ in 0..2 {
        if let Some((head, tail)) = cur.rsplit_once(':')
            && !tail.is_empty()
            && tail.chars().all(|c| c.is_ascii_digit())
            && !head.is_empty()
            && head.len() > 1
            && let Ok(num) = tail.parse::<u32>()
            && num > 0
        {
            numbers.push(num);
            cur = head;
        } else {
            break;
        }
    }
    match numbers.as_slice() {
        [col, line] => (cur, (Some(*line), Some(*col))),
        [line] => (cur, (Some(*line), None)),
        _ => (cur, (None, None)),
    }
}

pub(super) fn parse_line_col_fragment(fragment: &str) -> (Option<u32>, Option<u32>) {
    let trimmed = fragment.trim().trim_start_matches(['l', 'L']);
    if trimmed.is_empty() {
        return (None, None);
    }
    // Support `L123`, `L123C4`, `L123-L140` (jump to start line).
    let head = trimmed.split('-').next().unwrap_or(trimmed);
    if let Some((line_part, col_part)) = head.split_once(['c', 'C', ':']) {
        let line = line_part.parse::<u32>().ok().filter(|&n| n > 0);
        let col = col_part.parse::<u32>().ok().filter(|&n| n > 0);
        (line, col)
    } else {
        let line = head.parse::<u32>().ok().filter(|&n| n > 0);
        (line, None)
    }
}
