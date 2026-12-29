use super::*;

use crate::app::{HeldFiles, NEW_CONVERSATION_DRAFT_KEY, WindowSession};
use crate::composer::Dropped;
use crate::messages::{AutomationMsg, ComposerTarget, MemoryMsg, PluginMsg, ProjectPageMsg};
use crate::plugin_results::PanelKey;
use crate::store::{PluginsStoreStoreFields, RefusedFile};

impl LiliaDesktopApp {
    /// How many of `paths` the composer took.
    pub fn attach_composer_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        paths: Vec<PathBuf>,
    ) -> Result<usize, DesktopError> {
        self.attach_composer_files_with_ctx(window_id, cx, None, paths)
    }

    pub(in crate::app) fn attach_composer_files_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        paths: Vec<PathBuf>,
    ) -> Result<usize, DesktopError> {
        let Some(target) = self.composer_target(window_id)? else {
            return Ok(0);
        };
        self.attach_files_to(window_id, cx, context, target, paths, Vec::new())
    }

    /// The composer of what is open now, for files that take a while to read.
    pub(in crate::app) fn composer_target(
        &mut self,
        window_id: WindowId,
    ) -> Result<Option<ComposerTarget>, DesktopError> {
        let Some(session) = self.windows.get_mut(&window_id) else {
            return Ok(None);
        };
        let store = session.store;
        let conversation = store.shell().active_conversation_id().get_untracked();
        let page = if conversation.is_empty() {
            session.new_page(&store.shell().active_project_id().get_untracked())
        } else {
            0
        };
        let workspace = self.active_workspace_root(store)?;
        Ok(Some(ComposerTarget {
            conversation,
            page,
            workspace,
        }))
    }

    fn attach_files_to(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        target: ComposerTarget,
        paths: Vec<PathBuf>,
        silent: Vec<PathBuf>,
    ) -> Result<usize, DesktopError> {
        if self.guard_conversation_writable(window_id, cx, &target.conversation)? {
            return Ok(0);
        }
        let count = paths.len();
        let added =
            self.add_to_composer(window_id, cx, context, target, move |home, workspace| {
                let mut added = add_files(home, workspace, &paths);
                let silent = silent.iter();
                let silent = silent.map(|path| RefusedFile::new(path, "所在位置没有响应"));
                added.refused.extend(silent);
                added
            })?;
        Ok(added.unwrap_or(count))
    }

    pub(in crate::app) fn take_dropped(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        composer: Option<ComposerTarget>,
        dropped: Dropped,
    ) -> Result<(), DesktopError> {
        let Dropped {
            files,
            folders,
            silent,
        } = dropped;
        let is_for_composer = !files.is_empty() || !silent.is_empty();
        if composer.is_none()
            && !silent.is_empty()
            && let Some(store) = self.live_store(window_id, cx)
        {
            let note = format!("{} 个文件或文件夹所在位置没有响应", silent.len());
            self.show_toast(store, "warning", note);
            self.sync_window_toast(window_id, cx)?;
        }
        if let Some(mut target) = composer.filter(|_| is_for_composer) {
            // The page of the folder may show the same draft, where a mention would name a file of
            // the other project.
            if target.conversation.is_empty() && !folders.is_empty() {
                target.workspace = None;
            }
            let is_open = self.live_store(window_id, cx).is_some_and(|store| {
                store.shell().active_conversation_id().get_untracked() == target.conversation
            });
            match self.attach_files_to(window_id, cx, context, target, files, silent) {
                Ok(_) if is_open => self.focus_composer(window_id, cx),
                Ok(_) => {}
                Err(err) => self.record_error_status(window_id, cx, &err),
            }
        }
        for folder in folders {
            if let Err(err) = self.open_project_folder(window_id, cx, &folder.to_string_lossy()) {
                self.record_error_status(window_id, cx, &err);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    /// Runs `add`, in the background where there is one, and gives what it found to `target`.
    fn add_to_composer(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        target: ComposerTarget,
        add: impl FnOnce(&Path, Option<&Path>) -> AddedFiles + Send + 'static,
    ) -> Result<Option<usize>, DesktopError> {
        let ComposerTarget {
            conversation,
            page,
            workspace,
        } = target;
        let home = self.harness_read().paths().home().to_path_buf();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let added = Box::new(add(&home, workspace.as_deref()));
                dispatch_ctx.dispatch(
                    ConversationMsg::FilesAdded {
                        conversation,
                        page,
                        added,
                    }
                    .into(),
                );
            });
            return Ok(None);
        }
        let added = add(&home, workspace.as_deref());
        let count = added.mentions.len() + added.attachments.len();
        self.take_added_files(window_id, cx, None, &conversation, page, added)?;
        Ok(Some(count))
    }

    pub(in crate::app) fn take_added_files(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        conversation: &str,
        page: usize,
        mut added: AddedFiles,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let page = session
            .new_pages
            .get(page)
            .filter(|_| conversation.is_empty());
        let conversation = page.map_or(conversation, |page| &page.conversation);
        let conversation = conversation.to_owned();
        let is_open_in = |window: &WindowSession| {
            window
                .store
                .shell()
                .active_conversation_id()
                .get_untracked()
                == conversation
        };
        let is_open = is_open_in(session);
        // What that window shows would be saved over a draft changed behind its back.
        if !is_open
            && !conversation.is_empty()
            && let Some((id, _)) = self.windows.iter().find(|(_, it)| is_open_in(it))
        {
            let added = Box::new(added);
            self.tasks.dispatch(
                *id,
                ConversationMsg::FilesAdded {
                    conversation,
                    page: 0,
                    added,
                },
            );
            return Ok(());
        }
        // The page of another project shows the same draft, where a path would name another file.
        let shown_project = store.shell().active_project_id().get_untracked();
        if is_open
            && conversation.is_empty()
            && page.is_some_and(|page| page.project != shown_project)
        {
            let other_project = |path: String| RefusedFile::new(Path::new(&path), "项目已切换");
            let mentions = std::mem::take(&mut added.mentions).into_iter();
            added.refused.extend(mentions.map(other_project));
            added.note = None;
        }
        let AddedFiles {
            mentions,
            attachments: rows,
            refused,
            note,
        } = added;
        let composer = store.conversation().composer();
        let key = match conversation.as_str() {
            "" => NEW_CONVERSATION_DRAFT_KEY,
            conversation => conversation,
        };
        if !(mentions.is_empty() && rows.is_empty()) {
            let (draft, mut attachments) = if is_open {
                (
                    composer.draft_prompt().get_untracked(),
                    composer.composer_attachments().get_untracked(),
                )
            } else {
                let kept = self.persistence.conversation_draft(key).cloned();
                kept.unwrap_or_default()
            };
            let draft = mentions
                .iter()
                .fold(draft, |draft, path| append_mention(&draft, path));
            attachments.extend(rows.iter().cloned());
            if is_open {
                composer.draft_prompt().set_if_changed(draft.clone());
                composer
                    .composer_attachments()
                    .set_if_changed(attachments.clone());
                self.schedule_attachment_thumbnails(window_id, context, &rows);
            }
            // An edit of a sent message is not the draft of the conversation.
            let is_edit = is_open && composer.editing_user_turn_index().get_untracked().is_some();
            if !is_edit {
                self.persistence
                    .set_conversation_draft(key, draft, attachments);
                self.persist_drafts_sync();
            }
        }
        if let Some((tone, note)) = note.filter(|_| is_open) {
            self.show_toast(store, tone, note);
        }
        composer.refused_files().update(|shown| {
            if refused.is_empty() {
                shown.remove(&conversation);
            } else {
                shown.insert(conversation, refused);
            }
        });
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    /// Adds the image or the files of the clipboard during `Ctrl+V`. If it holds only text or is
    /// empty, returns `Ok(false)` silently, so that pasting text goes on.
    pub(super) fn try_paste_clipboard_attachments_for_shortcut(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<bool, DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(false);
        };
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if self
            .conversation_read_only_reason(store, &active_conversation)
            .is_some()
        {
            return Ok(false);
        }
        let Some(found) = crate::clipboard::read_attachments(&crate::clipboard::host()) else {
            return Ok(false);
        };
        let Some(target) = self.composer_target(window_id)? else {
            return Ok(false);
        };
        self.add_to_composer(window_id, cx, context, target, move |home, workspace| {
            add_from_clipboard(home, workspace, &found)
        })?;
        Ok(true)
    }

    pub fn paste_clipboard_attachments(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        self.paste_clipboard_attachments_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn paste_clipboard_attachments_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<bool, DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(false);
        };
        let active_conversation = store.shell().active_conversation_id().get_untracked();
        if self.guard_conversation_writable(window_id, cx, &active_conversation)? {
            return Ok(false);
        }
        let Some(target) = self.composer_target(window_id)? else {
            return Ok(false);
        };
        let clipboard = crate::clipboard::host();
        let added =
            self.add_to_composer(window_id, cx, context, target, move |home, workspace| {
                match crate::clipboard::read_attachments(&clipboard) {
                    Some(found) => add_from_clipboard(home, workspace, &found),
                    None => AddedFiles {
                        note: Some(("info", String::from("剪贴板中没有可粘贴的图片或文件"))),
                        ..AddedFiles::default()
                    },
                }
            })?;
        Ok(added != Some(0))
    }

    /// Notes what the user holds over a window. Which of it are folders is looked up once, and not
    /// here: a network drive that is gone answers late.
    pub(in crate::app) fn hold_files(
        &mut self,
        window: WindowId,
        context: &RuntimeProgramContext<DesktopMessage>,
        paths: &[PathBuf],
        over_composer: bool,
    ) {
        let held = self.composer.file_drag.as_mut();
        if let Some(held) = held.filter(|held| held.window == window && held.paths == paths) {
            held.over_composer = over_composer;
            return;
        }
        let paths = paths.to_vec();
        self.composer.file_drag = Some(HeldFiles {
            window,
            paths: paths.clone(),
            folders: paths.is_empty().then_some(0),
            over_composer,
        });
        if !paths.is_empty() {
            let context = context.clone();
            std::thread::spawn(move || {
                let folders = paths.iter().filter(|path| path.is_dir()).count();
                context.dispatch(ConversationMsg::DraggedFoldersCounted { paths, folders }.into());
            });
        }
    }

    /// Tells what a release would do with the files held over the window.
    pub(in crate::app) fn show_file_drag(&self, window_id: WindowId, cx: &mut AppContext) -> bool {
        let Some(session) = self.windows.get(&window_id) else {
            return false;
        };
        let held = self.composer.file_drag.as_ref();
        let drag = held
            .filter(|held| held.window == window_id)
            .and_then(|held| {
                let folders = held.folders?;
                let files = match held.paths.len() {
                    _ if !held.over_composer => Some(0),
                    0 => None,
                    all => Some(all - folders),
                };
                let is_taken = files != Some(0) || folders > 0;
                is_taken.then_some(FileDrag { files, folders })
            });
        let shown = session.store.conversation().composer().file_drag();
        if shown.get_untracked() == drag {
            return false;
        }
        shown.set(drag);
        let _ = cx.flush_reactive();
        true
    }

    pub fn remove_composer_attachment(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        attachment_id: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let mut attachments = store
            .conversation()
            .composer()
            .composer_attachments()
            .get_untracked();
        let mut removed_paths = Vec::new();
        attachments.retain(|item| {
            if item.id == attachment_id {
                removed_paths.push(item.stored_path.clone());
                false
            } else {
                true
            }
        });
        if !removed_paths.is_empty() {
            let attachments_root =
                crate::composer::attachments_dir(self.harness_read().paths().home());
            std::thread::spawn(move || {
                if let Ok(sandbox) = lilia_harness::WorkspaceSandbox::new(&attachments_root) {
                    for stored in removed_paths {
                        if let Some(file_name) =
                            Path::new(&stored).file_name().and_then(|n| n.to_str())
                            && let Ok(resolved) = sandbox.resolve_existing(file_name)
                        {
                            let _ = std::fs::remove_file(&resolved);
                        }
                    }
                }
            });
            let mut slots = store
                .conversation()
                .composer()
                .composer_attachment_slots()
                .get_untracked();
            slots.remove(attachment_id);
            store
                .conversation()
                .composer()
                .composer_attachment_slots()
                .set(slots);
            self.set_active_draft_attachments(window_id, cx, attachments);
            self.persist_drafts_sync();
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub fn select_mention_file(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        rel_path: &str,
    ) -> Result<(), DesktopError> {
        let Some(store) = self.live_store(window_id, cx) else {
            return Ok(());
        };
        let draft = store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked();
        let updated = apply_mention_selection(&draft, rel_path);
        self.set_active_draft_prompt(window_id, cx, updated);
        cx.flush_reactive()?;
        Ok(())
    }

    pub fn export_trajectory_jsonl(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        self.export_trajectory_jsonl_with_ctx(window_id, cx, None)
    }

    pub(in crate::app) fn export_trajectory_jsonl_with_ctx(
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
            self.show_toast(store, "warning", "当前没有可导出的活动任务轨迹");
            cx.flush_reactive()?;
            return Ok(());
        }
        let parsed = lilia_harness::ConversationId::new(&conversation_id)
            .map_err(lilia_harness::HarnessError::from)?;
        let safe_conversation: String = conversation_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();

        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            let harness = self.harness_arc();
            let fallback_rows = store.tools().subagents().trajectory().get_untracked();
            std::thread::spawn(move || {
                let events = {
                    let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                    guard.conversation_events(&parsed)
                };
                let message = match events {
                    Err(err) => CodingMsg::TrajectoryExportCompleted {
                        result: Err(err.to_string()),
                    },
                    Ok(events) => {
                        let jsonl = build_trajectory_jsonl(&events, &fallback_rows);
                        if jsonl.is_empty() {
                            CodingMsg::TrajectoryExportCompleted {
                                result: Err(String::from("当前任务暂无可导出的执行轨迹记录")),
                            }
                        } else {
                            CodingMsg::TrajectoryExportPrepared {
                                jsonl,
                                file_name: format!("{safe_conversation}.jsonl"),
                            }
                        }
                    }
                };
                dispatch_ctx.dispatch(message.into());
            });
            return Ok(());
        }

        let events = self.harness_read().conversation_events(&parsed)?;
        let fallback_rows = store.tools().subagents().trajectory().get_untracked();
        let jsonl = build_trajectory_jsonl(&events, &fallback_rows);
        if jsonl.is_empty() {
            self.show_toast(store, "info", "当前任务暂无可导出的执行轨迹记录");
            cx.flush_reactive()?;
            return Ok(());
        }

        let dir = self
            .harness_read()
            .paths()
            .product_artifacts_root()
            .join("trajectories");
        let target = dir.join(format!("{safe_conversation}.jsonl"));
        write_atomic_trajectory_file(&target, &jsonl)
            .map_err(|msg| DesktopError::Harness(lilia_harness::HarnessError::Agent(msg)))?;
        let display = target.to_string_lossy().into_owned();
        self.show_toast(store, "success", format!("已导出执行轨迹：{display}"));
        cx.flush_reactive()?;
        self.sync_window_toast(window_id, cx)?;
        Ok(())
    }

    pub fn execute_slash_command(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        raw_command: &str,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        let skills = store
            .conversation()
            .composer()
            .discovered_skills()
            .get_untracked();
        let Some(parsed) = parse_slash_command(raw_command, &skills) else {
            if let Some(unknown) = unrecognized_slash_command(raw_command, &skills) {
                self.show_toast(
                    store,
                    "warning",
                    format!("未知命令 /{unknown}，输入 /help 查看可用命令"),
                );
                self.sync_window_toast(window_id, cx)?;
                cx.flush_reactive()?;
                return Ok(true);
            }
            return Ok(false);
        };

        if matches!(
            parsed,
            ParsedSlashCommand::Plan
                | ParsedSlashCommand::Compact
                | ParsedSlashCommand::Effort(_)
                | ParsedSlashCommand::Permissions(_)
                | ParsedSlashCommand::Model(_)
                | ParsedSlashCommand::Skill { .. }
                | ParsedSlashCommand::McpPrompt { .. }
        ) {
            let active_conversation = store.shell().active_conversation_id().get_untracked();
            if self.guard_conversation_writable(window_id, cx, &active_conversation)? {
                return Ok(true);
            }
        }
        if matches!(parsed, ParsedSlashCommand::Skill { .. })
            && has_blocking_interaction_untracked(store)
        {
            self.show_toast(store, "warning", "请先处理当前待确认的审批或交互请求");
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(true);
        }

        self.set_active_draft_prompt(window_id, cx, String::new());

        match parsed {
            ParsedSlashCommand::Clear => {
                let project_id = store.shell().active_project_id().get_untracked();
                self.new_conversation_in_project(window_id, cx, &project_id)?;
                if let Some(session) = self.windows.get(&window_id) {
                    let store = session.store;
                    self.show_toast(store, "info", "已新建空白会话");
                }
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(true)
            }
            ParsedSlashCommand::Mode(target) => {
                let mode = match target.as_str() {
                    "standard" => Some(LiliaMode::Standard),
                    "code" => Some(LiliaMode::Code),
                    "minimal" => Some(LiliaMode::Minimal),
                    "creator" => Some(LiliaMode::Creator),
                    _ => None,
                };
                if let Some(mode) = mode {
                    let action_id = ActionId::new(crate::actions::action_id_for_mode(mode));
                    self.dispatch_window_action(window_id, cx, &action_id)?;
                    if let Some(session) = self.windows.get(&window_id) {
                        let store = session.store;
                        self.show_toast(
                            store,
                            "success",
                            format!("已切换到{}模式", crate::store::mode_label_zh(mode.as_str())),
                        );
                    }
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                } else {
                    self.show_toast(
                        store,
                        "warning",
                        "可用模式：standard、code、minimal、creator",
                    );
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::Plan => {
                self.toggle_plan_mode(window_id, cx)?;
                Ok(true)
            }
            ParsedSlashCommand::Compact => {
                self.compact_active_session_with_ctx(window_id, cx, context)?;
                Ok(true)
            }
            ParsedSlashCommand::Fork => {
                self.fork_conversation_at_turn(window_id, cx, None)?;
                Ok(true)
            }
            ParsedSlashCommand::Diff => {
                self.open_activity_detail(window_id, cx, WorkbenchTab::Diff, None)?;
                Ok(true)
            }
            ParsedSlashCommand::Help => {
                self.show_toast(
                    store,
                    "info",
                    "可用命令：/plan · /compact · /fork · /clear · /mode · /model · /effort · /permissions · /diff",
                );
                cx.flush_reactive()?;
                self.sync_window_toast(window_id, cx)?;
                Ok(true)
            }
            ParsedSlashCommand::Effort(target) => {
                let normalized = target.trim().to_ascii_lowercase();
                if matches!(normalized.as_str(), "auto" | "low" | "medium" | "high") {
                    self.set_conversation_reasoning_effort(window_id, cx, &normalized)?;
                } else {
                    self.show_toast(store, "warning", "可用推理深度：auto、low、medium、high");
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::Permissions(target) => {
                let normalized = target.trim().to_ascii_lowercase();
                if normalized.is_empty() {
                    self.select_settings_section(
                        window_id,
                        cx,
                        crate::store::SettingsSection::Permissions,
                    )?;
                } else if normalized == "plan" {
                    if !store
                        .conversation()
                        .composer()
                        .plan_mode_enabled()
                        .get_untracked()
                    {
                        self.toggle_plan_mode(window_id, cx)?;
                    }
                } else if matches!(
                    normalized.as_str(),
                    "ask" | "full" | "auto" | "auto_edit" | "read_only" | "readonly" | "bypass"
                ) {
                    self.set_conversation_permission_mode(window_id, cx, &normalized)?;
                } else {
                    self.show_toast(
                        store,
                        "warning",
                        "可用执行模式：ask、full、plan、read_only、bypass",
                    );
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::Model(query) => {
                let needle = query.trim().to_ascii_lowercase();
                if needle.is_empty() {
                    self.select_settings_section(
                        window_id,
                        cx,
                        crate::store::SettingsSection::Providers,
                    )?;
                    return Ok(true);
                }
                if needle == "default" || needle == "reset" || needle == "clear" {
                    return self
                        .set_conversation_model_override(window_id, cx, None, None)
                        .map(|_| true);
                }
                let matched_from_providers = store
                    .settings()
                    .providers()
                    .get_untracked()
                    .into_iter()
                    .find(|p| {
                        p.model.to_ascii_lowercase().contains(&needle)
                            || p.id.to_ascii_lowercase().contains(&needle)
                            || p.label.to_ascii_lowercase().contains(&needle)
                    })
                    .map(|p| (Some(p.id), Some(p.model)));
                let matched_from_catalog = if matched_from_providers.is_none() {
                    store
                        .conversation()
                        .composer()
                        .provider_models()
                        .get_untracked()
                        .into_iter()
                        .find_map(|(pid, models)| {
                            models
                                .into_iter()
                                .find(|m| m.to_ascii_lowercase().contains(&needle))
                                .map(|m| (Some(pid), Some(m)))
                        })
                } else {
                    None
                };
                if let Some((pid, model)) = matched_from_providers.or(matched_from_catalog) {
                    self.set_conversation_model_override(window_id, cx, pid, model)?;
                } else {
                    self.show_toast(store, "warning", format!("未找到匹配模型：{query}"));
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::Skill { name, args } => {
                if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
                    let harness = self.harness_arc();
                    let raw_owned = raw_command.to_owned();
                    std::thread::spawn(move || {
                        let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                        let prompt = if let Ok(Some(invocation)) =
                            guard.resolve_slash_skill(&raw_owned)
                        {
                            Some(invocation.expanded_prompt)
                        } else if let Some(skill) = skills.into_iter().find(|s| s.name == name) {
                            let instructions =
                                std::fs::read_to_string(&skill.path).unwrap_or_default();
                            Some(if args.is_empty() {
                                format!(
                                    "请遵循技能 `{name}` 的指令执行当前任务。\n\n{instructions}"
                                )
                            } else {
                                format!(
                                    "请遵循技能 `{name}` 的指令执行以下需求：{args}\n\n{instructions}"
                                )
                            })
                        } else {
                            None
                        };
                        drop(guard);
                        if let Some(prompt) = prompt {
                            dispatch_ctx.dispatch(
                                ConversationMsg::SkillPromptLoaded {
                                    skill_name: name,
                                    prompt,
                                }
                                .into(),
                            );
                        }
                    });
                    return Ok(true);
                }
                let prompt = if let Ok(Some(invocation)) =
                    self.harness_read().resolve_slash_skill(raw_command)
                {
                    invocation.expanded_prompt
                } else if let Some(skill) = skills.into_iter().find(|s| s.name == name) {
                    let instructions = std::fs::read_to_string(&skill.path).unwrap_or_default();
                    if args.is_empty() {
                        format!("请遵循技能 `{name}` 的指令执行当前任务。\n\n{instructions}")
                    } else {
                        format!("请遵循技能 `{name}` 的指令执行以下需求：{args}\n\n{instructions}")
                    }
                } else {
                    return Ok(false);
                };
                if let Some(ctx) = context {
                    self.start_async_submit_prompt(window_id, cx, ctx, Some(prompt), false)?;
                } else {
                    self.set_active_draft_prompt(window_id, cx, prompt);
                    self.show_toast(store, "info", format!("已载入技能 `{name}`"));
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
            ParsedSlashCommand::McpPrompt { server, name, args } => {
                let workspace = self.window_workspace(store)?;
                let args_val =
                    (!args.trim().is_empty()).then(|| serde_json::json!({ "input": args.trim() }));
                if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
                    let harness = self.harness_arc();
                    let label = format!("mcp:{server}:{name}");
                    std::thread::spawn(move || {
                        let guard = harness.read().unwrap_or_else(|e| e.into_inner());
                        let loaded = guard
                            .settings_of(&workspace)
                            .get_mcp_prompt(&server, &name, args_val);
                        drop(guard);
                        if let Ok(val) = loaded {
                            let prompt = crate::composer::format_mcp_prompt_value(&val, &label);
                            dispatch_ctx.dispatch(
                                ConversationMsg::SkillPromptLoaded {
                                    skill_name: label,
                                    prompt,
                                }
                                .into(),
                            );
                        }
                    });
                    return Ok(true);
                }
                let val = self
                    .harness_read()
                    .settings_of(&workspace)
                    .get_mcp_prompt(&server, &name, args_val)?;
                let prompt =
                    crate::composer::format_mcp_prompt_value(&val, &format!("mcp:{server}:{name}"));
                if let Some(ctx) = context {
                    self.start_async_submit_prompt(window_id, cx, ctx, Some(prompt), false)?;
                } else {
                    self.set_active_draft_prompt(window_id, cx, prompt);
                    self.show_toast(store, "info", format!("已载入 MCP 提示 `{server}:{name}`"));
                    cx.flush_reactive()?;
                    self.sync_window_toast(window_id, cx)?;
                }
                Ok(true)
            }
        }
    }

    pub fn is_command_palette_active(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? else {
            return Ok(false);
        };
        let palette_id = session.command_palette.stable_id();
        Ok(session.store.shell().command_palette_open().get_untracked()
            && cx
                .world()
                .overlay_host(overlay_id)
                .is_some_and(|state| state.active == Some(palette_id)))
    }

    pub(crate) fn build_command_palette_items(
        &self,
        window_id: WindowId,
        cx: &AppContext,
        query: &str,
    ) -> Vec<nana_ui::runtime::CommandPaletteItem> {
        let key_ctx = self.key_context_for_palette(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Vec::new();
        };
        let mut items = session
            .registry
            .palette_items(query, &key_ctx, Some(&session.keymap));
        let store = session.store;
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|token| token.to_lowercase())
            .collect();
        let matches_query = |haystack: &str| {
            if tokens.is_empty() {
                return true;
            }
            let lower = haystack.to_lowercase();
            tokens.iter().all(|tok| lower.contains(tok.as_str()))
        };

        let active_project_id = store.shell().active_project_id().get_untracked();
        let active_conversation_id = store.shell().active_conversation_id().get_untracked();
        let projects = store.shell().projects().get_untracked();
        let conversations = store.shell().conversations().get_untracked();
        let providers = store.settings().providers().get_untracked();
        let profiles = store
            .conversation()
            .composer()
            .custom_profiles()
            .get_untracked();
        let archived_conversation_ids = store.shell().archived_conversation_ids().get_untracked();
        let archived_project_ids = store.shell().archived_project_ids().get_untracked();

        let project_limit = if tokens.is_empty() { 4 } else { 12 };
        let mut added_projects = 0usize;
        for project in &projects {
            let haystack = format!("项目 project {} {}", project.name, project.workspace_path);
            if !matches_query(&haystack) {
                continue;
            }
            let label = if project.id == active_project_id {
                format!("{}（当前）", project.name)
            } else {
                project.name.clone()
            };
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.project:{}", project.id)),
                    label,
                )
                .category("项目"),
            );
            added_projects += 1;
            if added_projects >= project_limit {
                break;
            }
        }

        let conversation_limit = if tokens.is_empty() { 5 } else { 15 };
        let mut added_conversations = 0usize;
        for conversation in &conversations {
            let is_archived = archived_conversation_ids
                .iter()
                .any(|id| id == &conversation.id)
                || archived_project_ids
                    .iter()
                    .any(|id| id == &conversation.project_id);
            if tokens.is_empty() && (is_archived || conversation.of_workflow_run) {
                continue;
            }
            let project_name = projects
                .iter()
                .find(|p| p.id == conversation.project_id)
                .map(|p| p.name.as_str())
                .unwrap_or("");
            let haystack = format!("任务 会话 task {} {}", conversation.title, project_name);
            if !matches_query(&haystack) {
                continue;
            }
            let mut label = if project_name.is_empty() {
                conversation.title.clone()
            } else {
                format!("{} · {}", conversation.title, project_name)
            };
            if is_archived {
                label.push_str("（已归档）");
            }
            if conversation.id == active_conversation_id {
                label.push_str("（当前）");
            }
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.task:{}", conversation.id)),
                    label,
                )
                .category("任务"),
            );
            added_conversations += 1;
            if added_conversations >= conversation_limit {
                break;
            }
        }

        let provider_limit = if tokens.is_empty() { 4 } else { 12 };
        let mut added_providers = 0usize;
        for provider in &providers {
            let haystack = format!(
                "模型 provider model {} {} {}",
                provider.label, provider.model, provider.id
            );
            if !matches_query(&haystack) {
                continue;
            }
            let mut label = format!("{} · {}", provider.label, provider.model);
            if provider.is_default {
                label.push_str("（默认）");
            }
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.provider:{}", provider.id)),
                    label,
                )
                .category("模型"),
            );
            added_providers += 1;
            if added_providers >= provider_limit {
                break;
            }
        }

        let profile_limit = if tokens.is_empty() { 4 } else { 10 };
        let mut added_profiles = 0usize;
        for profile in &profiles {
            let base_label = crate::store::mode_label_zh(&profile.base_mode);
            let haystack = format!(
                "配置 profile {} {} {} {} {}",
                profile.label, profile.name, profile.base_mode, base_label, profile.model_id
            );
            if !matches_query(&haystack) {
                continue;
            }
            let mut label = format!("{}（{}）", profile.label, base_label);
            if profile.is_active {
                label.push_str("（当前）");
            }
            items.push(
                nana_ui::runtime::CommandPaletteItem::new(
                    ActionId::new(format!("jump.profile:{}", profile.name)),
                    label,
                )
                .category("配置"),
            );
            added_profiles += 1;
            if added_profiles >= profile_limit {
                break;
            }
        }

        for plugin in store.plugins().interfaces().get_untracked().iter() {
            for panel in &plugin.ui.panels {
                let label = format!("打开 {}（{}）", panel.title, plugin.plugin_id);
                if matches_query(&format!("{label} {}", plugin.name)) {
                    let key = PanelKey {
                        plugin_id: plugin.plugin_id.clone(),
                        panel_id: panel.id.clone(),
                    };
                    let action = ActionId::new(format!("jump.plugin-panel:{}", key.text()));
                    let item = nana_ui::runtime::CommandPaletteItem::new(action, label);
                    items.push(item.category("扩展"));
                }
            }
        }

        let file_limit = if tokens.is_empty() { 6 } else { 16 };
        session
            .store
            .tools()
            .files()
            .workspace_files()
            .with(|workspace_files| {
                let mut added_files = 0usize;
                for entry in workspace_files {
                    if entry.is_dir {
                        continue;
                    }
                    let haystack = format!("文件 file {}", entry.path);
                    if !matches_query(&haystack) {
                        continue;
                    }
                    items.push(
                        nana_ui::runtime::CommandPaletteItem::new(
                            ActionId::new(format!("jump.file:{}", entry.path)),
                            entry.path.clone(),
                        )
                        .category("文件"),
                    );
                    added_files += 1;
                    if added_files >= file_limit {
                        break;
                    }
                }
            });

        items
    }

    pub fn open_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let _ = self.close_sidebar_context_menu(window_id, cx);
        let _ = self.ensure_flat_workspace_index_fresh(window_id, None);
        let items = self.build_command_palette_items(window_id, cx, "");
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        if session.store.shell().confirm_open().get_untracked() || session.pending_confirm.is_some()
        {
            return Ok(false);
        }
        let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? else {
            return Ok(false);
        };
        cx.update_component(session.command_palette, |palette, _| {
            palette.items = items;
            palette.filtered_items = true;
            palette.state = TextInputState::new("");
            palette.selected = 0;
        })?;
        let opened = cx.activate_overlay(
            Entity::<OverlayHost>::from_stable_id(overlay_id),
            session.command_palette,
        )?;
        session.store.shell().command_palette_open().set(true);
        cx.flush_reactive()?;
        Ok(opened)
    }

    pub fn close_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let palette_id = session.command_palette.stable_id();
        let dismissed = if let Some(overlay_id) = cx.read(session.shell, |s| s.overlay)? {
            let active = cx
                .world()
                .overlay_host(overlay_id)
                .and_then(|state| state.active);
            if active == Some(palette_id) {
                cx.dismiss_overlay(Entity::<OverlayHost>::from_stable_id(overlay_id))?
            } else {
                false
            }
        } else {
            false
        };
        if session.store.shell().command_palette_open().get_untracked() {
            session.store.shell().command_palette_open().set(false);
        }
        cx.flush_reactive()?;
        Ok(dismissed)
    }

    pub fn toggle_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<bool, DesktopError> {
        if self.is_command_palette_active(window_id, cx)? {
            self.close_command_palette(window_id, cx)
        } else {
            self.open_command_palette(window_id, cx)
        }
    }

    pub fn search_command_palette(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        query: &str,
    ) -> Result<(), DesktopError> {
        let items = self.build_command_palette_items(window_id, cx, query);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        cx.update_component(session.command_palette, |palette, _| {
            palette.items = items;
            palette.selected = 0;
        })?;
        Ok(())
    }

    pub fn select_command_palette_action(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        action: &ActionId,
    ) -> Result<(), DesktopError> {
        self.close_command_palette(window_id, cx)?;
        let Some(normalized) = action.normalized() else {
            return Ok(());
        };
        let raw = normalized.as_str();
        if let Some(panel) = raw.strip_prefix("jump.plugin-panel:") {
            return match PanelKey::parse(panel) {
                Some(key) => {
                    let open = PluginMsg::OpenPanel(key);
                    self.handle_plugin_message(window_id, cx, context, open)
                }
                None => Ok(()),
            };
        }
        if let Some(project_id) = raw.strip_prefix("jump.project:") {
            if let Some(session) = self.windows.get(&window_id)
                && session
                    .store
                    .shell()
                    .active_tab()
                    .get_untracked()
                    .is_full_page()
            {
                session
                    .store
                    .shell()
                    .active_tab()
                    .set(WorkbenchTab::Conversation);
            }
            return self.select_project(window_id, cx, project_id);
        }
        if let Some(conversation_id) = raw.strip_prefix("jump.task:") {
            if let Some(session) = self.windows.get(&window_id)
                && session
                    .store
                    .shell()
                    .active_tab()
                    .get_untracked()
                    .is_full_page()
            {
                session
                    .store
                    .shell()
                    .active_tab()
                    .set(WorkbenchTab::Conversation);
            }
            return self.select_conversation(window_id, cx, conversation_id);
        }
        if let Some(provider_id) = raw.strip_prefix("jump.provider:") {
            return self.set_default_provider(window_id, cx, provider_id);
        }
        if let Some(profile_name) = raw.strip_prefix("jump.profile:") {
            return self.activate_custom_profile_action(window_id, cx, profile_name);
        }
        if let Some(file_path) = raw.strip_prefix("jump.file:") {
            let file_path = file_path.to_owned();
            if let Some(session) = self.windows.get(&window_id)
                && session
                    .store
                    .shell()
                    .active_tab()
                    .get_untracked()
                    .is_full_page()
            {
                session
                    .store
                    .shell()
                    .active_tab()
                    .set(WorkbenchTab::Conversation);
            }
            self.open_activity_detail(window_id, cx, WorkbenchTab::Files, None)?;
            return self.select_workspace_file_with_ctx(window_id, cx, context, &file_path);
        }

        let key_ctx = self.key_context_for_window(window_id, cx);
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        if !session.registry.is_available(&normalized, &key_ctx) {
            return Ok(());
        }
        if normalized.as_str() == ACTION_OPEN_PROJECT
            && let Some(ctx) = context
        {
            ctx.dispatch(ShellMsg::PickProjectFolder.into());
            return Ok(());
        }
        self.dispatch_window_action(window_id, cx, &normalized)
    }

    pub fn handle_key_shortcut(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        key: &KeyInput,
        prevent_default: bool,
    ) -> Result<bool, DesktopError> {
        if key.state != KeyState::Pressed || key.repeat {
            return Ok(false);
        }
        let logical = key.logical.0.as_ref();

        let primary = (key.modifiers.control || key.modifiers.meta) && !key.modifiers.alt;
        let lower = logical.to_ascii_lowercase();
        let open_modal = self
            .windows
            .get(&window_id)
            .and_then(|s| active_modal_untracked(s.store));
        let palette_active = self.is_command_palette_active(window_id, cx)?;
        let modal_open = open_modal.is_some() || palette_active;
        let active_tab = self
            .windows
            .get(&window_id)
            .map(|s| s.store.shell().active_tab().get_untracked());
        // What a full page hides must not be answered from there.
        let conversation_hidden = active_tab.is_some_and(WorkbenchTab::is_full_page);

        if primary && !key.modifiers.shift && lower == "v" && !modal_open {
            let can_paste_composer = self.windows.get(&window_id).is_some_and(|s| {
                let shell = s.store.shell();
                if shell.active_tab().get_untracked().is_full_page()
                    || !shell.renaming_project_id().get_untracked().is_empty()
                    || !shell.renaming_conversation_id().get_untracked().is_empty()
                {
                    return false;
                }
                let doc_ctx = cx.document_key_context(s.document, KeyContext::new(["workbench"]));
                if doc_ctx.contains(CONTEXT_SURFACE_INPUT) {
                    return false;
                }
                if doc_ctx.contains(CONTEXT_TEXT_INPUT) {
                    let composer_node = s
                        .targets
                        .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT);
                    let focused = cx.world().focused(s.document);
                    match (composer_node, focused) {
                        (Some(comp), Some(foc)) => is_same_or_descendant(cx.world(), foc, comp),
                        _ => false,
                    }
                } else {
                    true
                }
            });
            if can_paste_composer
                && self.try_paste_clipboard_attachments_for_shortcut(window_id, cx, context)?
            {
                return Ok(true);
            }
            if prevent_default {
                return Ok(false);
            }
        }

        if prevent_default {
            return Ok(false);
        }

        if primary
            && ((!key.modifiers.shift && matches!(lower.as_str(), "k" | "p"))
                || (key.modifiers.shift && lower == "p"))
        {
            // The palette replaces whatever overlay is up, which would drop an unsaved form.
            if modal_open && !palette_active {
                return Ok(false);
            }
            return self.toggle_command_palette(window_id, cx);
        }

        if logical == "Escape" {
            if palette_active {
                return self.close_command_palette(window_id, cx);
            }
            if let Some(surface) = open_modal {
                return self.close_modal_surface(window_id, cx, context, surface);
            }
            let Some(session) = self.windows.get(&window_id) else {
                return Ok(false);
            };
            let store = session.store;
            if !store
                .shell()
                .renaming_project_id()
                .get_untracked()
                .is_empty()
                || !store
                    .shell()
                    .renaming_conversation_id()
                    .get_untracked()
                    .is_empty()
            {
                self.cancel_rename(window_id, cx)?;
                return Ok(true);
            }
            if active_tab == Some(WorkbenchTab::Tasks) {
                if store.shell().toast_visible().get_untracked() {
                    self.dismiss_toast(window_id, cx)?;
                    return Ok(true);
                }
                return Ok(false);
            }
            if active_tab == Some(WorkbenchTab::Settings) {
                self.select_tab(window_id, cx, WorkbenchTab::Conversation)?;
                return Ok(true);
            }
            if store
                .conversation()
                .timeline()
                .search_open()
                .get_untracked()
            {
                self.close_conversation_search(window_id, cx)?;
                return Ok(true);
            }
            if store
                .conversation()
                .composer()
                .editing_user_turn_index()
                .get_untracked()
                .is_some()
            {
                self.cancel_edit_user_message(window_id, cx)?;
                return Ok(true);
            }
            let active_conversation = store.shell().active_conversation_id().get_untracked();
            if has_blocking_interaction_untracked(store)
                && !modal_open
                && !conversation_hidden
                && crate::store::conversation_read_only_reason_untracked(
                    store,
                    &active_conversation,
                )
                .is_none()
            {
                if let Some(approval) = store
                    .conversation()
                    .interactions()
                    .approvals()
                    .get_untracked()
                    .first()
                {
                    let reason = store
                        .conversation()
                        .interactions()
                        .approval_rejection_reasons()
                        .get_untracked()
                        .get(&approval.action_id)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    let resolution = crate::app::ApprovalResolution {
                        session_id: approval.session_id.clone(),
                        turn_id: approval.turn_id.clone(),
                        action_id: approval.action_id.clone(),
                        version: approval.version,
                        approved: false,
                        shown: None,
                    };
                    if let Some(ctx) = context {
                        self.start_async_approval_with_reason(
                            window_id, cx, ctx, resolution, reason,
                        )?;
                    } else {
                        self.resolve_approval_with_reason(window_id, cx, resolution, reason)?;
                    }
                    return Ok(true);
                }
                if let Some(ask) = store
                    .conversation()
                    .interactions()
                    .pending_ask_users()
                    .get_untracked()
                    .first()
                    && let Some(ctx) = context
                {
                    self.start_async_cancel_interaction(window_id, cx, ctx, &ask.interaction_id)?;
                    return Ok(true);
                }
                if let Some(plan) = store
                    .conversation()
                    .interactions()
                    .pending_plan_reviews()
                    .get_untracked()
                    .first()
                    && let Some(ctx) = context
                {
                    self.start_async_cancel_interaction(window_id, cx, ctx, &plan.interaction_id)?;
                    return Ok(true);
                }
            }
            if !self.is_conversation_running(store, &active_conversation) {
                if store.shell().toast_visible().get_untracked() {
                    self.dismiss_toast(window_id, cx)?;
                    return Ok(true);
                }
                return Ok(false);
            }
        }

        let surface_input_focused = self.windows.get(&window_id).is_some_and(|s| {
            cx.document_key_context(s.document, KeyContext::new(["workbench"]))
                .contains(CONTEXT_SURFACE_INPUT)
        });
        let text_input_focused = self.windows.get(&window_id).is_some_and(|s| {
            cx.document_key_context(s.document, KeyContext::new(["workbench"]))
                .contains(CONTEXT_TEXT_INPUT)
        });

        if !modal_open
            && !conversation_hidden
            && let Some(store) = self.windows.get(&window_id).map(|s| s.store)
            && has_blocking_interaction_untracked(store)
            && crate::store::conversation_read_only_reason_untracked(
                store,
                &store.shell().active_conversation_id().get_untracked(),
            )
            .is_none()
        {
            if primary && !key.modifiers.shift && !key.modifiers.alt && logical == "Enter" {
                let approvals = store
                    .conversation()
                    .interactions()
                    .approvals()
                    .get_untracked();
                if !approvals.is_empty() {
                    // Like "approve all", it leaves finishing a task to the card.
                    let Some(approval) = approvals.iter().find(|row| row.counts_for_approve_all())
                    else {
                        return Ok(true);
                    };
                    let resolution = crate::app::ApprovalResolution {
                        session_id: approval.session_id.clone(),
                        turn_id: approval.turn_id.clone(),
                        action_id: approval.action_id.clone(),
                        version: approval.version,
                        approved: true,
                        shown: None,
                    };
                    if let Some(ctx) = context {
                        self.start_async_approval_with_reason(
                            window_id, cx, ctx, resolution, None,
                        )?;
                    } else {
                        self.resolve_approval_with_reason(window_id, cx, resolution, None)?;
                    }
                    return Ok(true);
                }
                if let Some(plan) = store
                    .conversation()
                    .interactions()
                    .pending_plan_reviews()
                    .get_untracked()
                    .first()
                    && let Some(ctx) = context
                {
                    self.start_async_approve_plan(window_id, cx, ctx, &plan.interaction_id)?;
                    return Ok(true);
                }
                if let Some(ask) = store
                    .conversation()
                    .interactions()
                    .pending_ask_users()
                    .get_untracked()
                    .first()
                {
                    let selected = store
                        .conversation()
                        .interactions()
                        .ask_user_selected()
                        .get_untracked();
                    let free_texts = store
                        .conversation()
                        .interactions()
                        .ask_user_free_texts()
                        .get_untracked();
                    let ready = !ask.questions.is_empty()
                        && ask.questions.iter().all(|q| {
                            let opt_prefix = format!("{}::{}::", ask.interaction_id, q.id);
                            let has_opt = selected.iter().any(|s| s.starts_with(&opt_prefix));
                            let free_key = format!("{}::{}", ask.interaction_id, q.id);
                            let has_free = q.allow_free_text
                                && free_texts
                                    .get(&free_key)
                                    .is_some_and(|v| !v.trim().is_empty());
                            has_opt || has_free
                        });
                    if ready && let Some(ctx) = context {
                        self.start_async_submit_ask_user(window_id, cx, ctx, &ask.interaction_id)?;
                        return Ok(true);
                    }
                }
            }
            if !primary
                && !key.modifiers.alt
                && !key.modifiers.shift
                && !surface_input_focused
                && !text_input_focused
                && logical.len() == 1
                && let Some(ch) = logical.chars().next()
                && ('1'..='9').contains(&ch)
                && let Some(ask) = store
                    .conversation()
                    .interactions()
                    .pending_ask_users()
                    .get_untracked()
                    .first()
                && let Some(q) = ask.questions.iter().find(|q| !q.options.is_empty())
            {
                let idx = (ch as u8 - b'1') as usize;
                if let Some(opt) = q.options.get(idx) {
                    self.toggle_ask_user_option(
                        window_id,
                        cx,
                        &ask.interaction_id,
                        &q.id,
                        &opt.value,
                        q.multi_select,
                    )?;
                    return Ok(true);
                }
            }
        }

        if !modal_open && primary && !key.modifiers.alt {
            let next_zoom = match logical {
                "=" | "+" => Some(((self.ui.content_zoom + 0.1) * 10.0).round() / 10.0),
                "-" if !key.modifiers.shift => {
                    Some(((self.ui.content_zoom - 0.1) * 10.0).round() / 10.0)
                }
                "0" if !key.modifiers.shift => Some(1.0),
                _ => None,
            };
            if let Some(zoom) = next_zoom.map(|z| z.clamp(0.5, 2.0)) {
                self.ui.content_zoom = zoom;
                self.ui
                    .pending_window_commands
                    .push(WindowCommand::SetContentZoom {
                        id: window_id,
                        zoom,
                    });
                return Ok(true);
            }
        }

        if !modal_open
            && !primary
            && !key.modifiers.alt
            && logical == "Enter"
            && key.modifiers.shift
        {
            let search_focused = self.windows.get(&window_id).is_some_and(|s| {
                s.store
                    .conversation()
                    .timeline()
                    .search_open()
                    .get_untracked()
                    && s.targets
                        .mounted_node_id(cx.world(), crate::target_ids::CONVERSATION_SEARCH_INPUT)
                        .zip(cx.world().focused(s.document))
                        .is_some_and(|(search_node, foc)| {
                            is_same_or_descendant(cx.world(), foc, search_node)
                        })
            });
            if search_focused {
                self.step_conversation_search_match(window_id, cx, -1)?;
                return Ok(true);
            }
        }

        if !modal_open
            && !primary
            && !key.modifiers.alt
            && !key.modifiers.shift
            && matches!(logical, "ArrowUp" | "ArrowDown")
        {
            let composer_focused = self.windows.get(&window_id).is_some_and(|s| {
                s.targets
                    .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
                    .zip(cx.world().focused(s.document))
                    .is_some_and(|(comp, foc)| is_same_or_descendant(cx.world(), foc, comp))
            });
            if composer_focused
                && self.try_navigate_prompt_history(window_id, cx, logical == "ArrowUp")?
            {
                return Ok(true);
            }
        }

        let key_ctx = self.key_context_for_window(window_id, cx);
        if let Some(stroke) = CapturedStroke::from_canonical(key) {
            let matched = {
                let Some(session) = self.windows.get_mut(&window_id) else {
                    return Ok(false);
                };
                session.keymap.resolve(
                    &mut session.keymap_state,
                    stroke,
                    &key_ctx,
                    &session.registry,
                )
            };
            match matched {
                KeymapMatch::Dispatch(action) => {
                    // A panel's shortcut also puts it away; picking it by name only opens it.
                    if let Some(tab) =
                        tab_for_action_id(&action).filter(|tab| tab.is_inspector_detail())
                    {
                        self.toggle_right_panel(window_id, cx, tab)?;
                    } else {
                        self.dispatch_window_action(window_id, cx, &action)?;
                    }
                    return Ok(true);
                }
                KeymapMatch::Pending => return Ok(true),
                KeymapMatch::NoMatch => {}
            }
        }

        if primary && !modal_open && lower == "s" {
            let dirty_file = self.windows.get(&window_id).is_some_and(|s| {
                let active_tab = s.store.shell().active_tab().get_untracked();
                let files_visible = active_tab == WorkbenchTab::Files
                    || (!active_tab.is_full_page()
                        && s.store.shell().inspector_visible().get_untracked()
                        && normalize_right_panel(
                            s.store.shell().active_right_panel().get_untracked(),
                        ) == WorkbenchTab::Files);
                files_visible
                    && !s
                        .store
                        .tools()
                        .files()
                        .selected_file_path()
                        .get_untracked()
                        .is_empty()
                    && s.store
                        .tools()
                        .files()
                        .selected_file_dirty()
                        .get_untracked()
                    && !s
                        .store
                        .tools()
                        .files()
                        .selected_file_readonly()
                        .get_untracked()
            });
            if dirty_file {
                self.save_workspace_file(window_id, cx, context)?;
                return Ok(true);
            }
        }

        Ok(false)
    }

    /// `Escape` on an open modal. `Ok(false)` leaves the key to the overlay itself.
    fn close_modal_surface(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        surface: ModalSurface,
    ) -> Result<bool, DesktopError> {
        match surface {
            ModalSurface::CommandPalette => return self.close_command_palette(window_id, cx),
            ModalSurface::WorkspaceSettings => self.close_workspace_settings(window_id, cx)?,
            ModalSurface::MarkdownLightbox => self.close_markdown_lightbox(window_id, cx)?,
            ModalSurface::BrowserImagePreview => {
                return self.close_browser_image_preview(window_id, cx);
            }
            ModalSurface::ArtifactPreview => self.close_artifact_preview(window_id, cx)?,
            ModalSurface::CheckpointRestore => {
                self.close_checkpoint_restore_dialog(window_id, cx)?;
            }
            ModalSurface::ReplaceAnswers => self.cancel_replacement(window_id, cx)?,
            ModalSurface::SubagentWorktreeDiff => {
                if let Some(session) = self.windows.get(&window_id) {
                    session
                        .store
                        .tools()
                        .subagents()
                        .subagent_worktree_diff_open()
                        .set(false);
                    cx.flush_reactive()?;
                }
            }
            ModalSurface::ProjectCommands => {
                self.answer_project_commands(window_id, cx, false)?;
            }
            ModalSurface::PluginOffer => {
                let answer = PluginMsg::AnswerOffer { allowed: false };
                self.handle_plugin_message(window_id, cx, context, answer)?;
            }
            ModalSurface::MergeConversation => {
                self.handle_workplace_message(window_id, cx, context, WorkplaceMsg::CloseMerge)?;
            }
            ModalSurface::NewTask => {
                self.handle_project_page_message(
                    window_id,
                    cx,
                    context,
                    ProjectPageMsg::HideNewTask,
                )?;
            }
            ModalSurface::AutomationEditor => {
                self.handle_project_page_message(
                    window_id,
                    cx,
                    context,
                    ProjectPageMsg::Automation(AutomationMsg::HideEditor),
                )?;
            }
            ModalSurface::MergeMemories => {
                self.handle_memory_message(window_id, cx, context, MemoryMsg::HideMerge)?;
            }
            ModalSurface::Confirm => return Ok(false),
            ModalSurface::SettingsEditor => {
                self.handle_settings_message(window_id, cx, context, SettingsMsg::CloseEditor)?;
            }
        }
        Ok(true)
    }

    pub(in crate::app) fn cycle_composer_mode_or_plan(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store.shell().active_tab().get_untracked().is_full_page() {
            return Ok(());
        }
        let plan_on = store
            .conversation()
            .composer()
            .plan_mode_enabled()
            .get_untracked();
        let perm = store
            .conversation()
            .composer()
            .permission_mode()
            .get_untracked();
        if !plan_on && perm == "ask" {
            self.set_conversation_permission_mode(window_id, cx, "full")?;
        } else if !plan_on {
            self.toggle_plan_mode(window_id, cx)?;
        } else {
            self.set_conversation_permission_mode(window_id, cx, "ask")?;
        }
        Ok(())
    }

    pub(crate) fn try_navigate_prompt_history(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        up: bool,
    ) -> Result<bool, DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(false);
        };
        let store = session.store;
        let current_draft = store
            .conversation()
            .composer()
            .draft_prompt()
            .get_untracked();
        if current_draft.contains('\n') {
            let caret = session
                .targets
                .mounted_node_id(cx.world(), crate::target_ids::COMPOSER_INPUT)
                .and_then(|nid| {
                    cx.read(
                        Entity::<nana_ui::runtime::TextArea>::from_stable_id(nid),
                        |ta| ta.state.selection.focus.min(ta.state.value.len()),
                    )
                    .ok()
                });
            if let Some(pos) = caret {
                let pos = pos.min(current_draft.len());
                if up && current_draft[..pos].contains('\n') {
                    return Ok(false);
                }
                if !up && current_draft[pos..].contains('\n') {
                    return Ok(false);
                }
            }
        }
        if let Some(idx) = self.composer.prompt_history_cursor
            && self
                .composer
                .prompt_history
                .get(idx)
                .is_some_and(|entry| *entry != current_draft)
        {
            self.composer.prompt_history_cursor = None;
        }
        if up {
            if self.composer.prompt_history.is_empty() {
                return Ok(false);
            }
            let next_idx = match self.composer.prompt_history_cursor {
                None => {
                    if !current_draft.trim().is_empty() {
                        return Ok(false);
                    }
                    self.composer.prompt_history_stash = current_draft;
                    self.composer.prompt_history.len() - 1
                }
                Some(idx) => idx.saturating_sub(1),
            };
            self.composer.prompt_history_cursor = Some(next_idx);
            let next_text = self.composer.prompt_history[next_idx].clone();
            self.set_active_draft_prompt(window_id, cx, next_text);
            cx.flush_reactive()?;
            Ok(true)
        } else {
            let Some(idx) = self.composer.prompt_history_cursor else {
                return Ok(false);
            };
            if idx + 1 < self.composer.prompt_history.len() {
                let next_idx = idx + 1;
                self.composer.prompt_history_cursor = Some(next_idx);
                let next_text = self.composer.prompt_history[next_idx].clone();
                self.set_active_draft_prompt(window_id, cx, next_text);
            } else {
                self.composer.prompt_history_cursor = None;
                let restored = std::mem::take(&mut self.composer.prompt_history_stash);
                self.set_active_draft_prompt(window_id, cx, restored);
            }
            cx.flush_reactive()?;
            Ok(true)
        }
    }
}
