use super::*;

impl LiliaDesktopApp {
    pub fn handle_lsp_diagnostics_updated(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        diagnostics: Vec<LspDiagnosticRow>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if active_workspace_id(store) == project_id
            && store.tools().files().lsp_diagnostics().get_untracked() != diagnostics
        {
            store.tools().files().lsp_diagnostics().set(diagnostics);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn open_workspace_file_at_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line_one_based: u32,
        character_one_based: u32,
    ) -> Result<(), DesktopError> {
        let normalized = path.trim().replace('\\', "/");
        if normalized.is_empty() {
            return Ok(());
        }
        if let Some(session) = self.windows.get(&window_id) {
            let store = session.store;
            let next_seq = store
                .tools()
                .files()
                .pending_editor_jump()
                .get_untracked()
                .map(|(_, _, _, seq)| seq.saturating_add(1))
                .unwrap_or(1);
            store.tools().files().pending_editor_jump().set(Some((
                normalized.clone(),
                line_one_based.max(1),
                character_one_based.max(1),
                next_seq,
            )));
            if store.tools().files().selected_file_path().get_untracked() == normalized {
                cx.flush_reactive()?;
                return Ok(());
            }
        }
        self.select_workspace_file_with_ctx(window_id, cx, context, &normalized)
    }

    pub(crate) fn resolve_live_editor_cursor(
        &self,
        window_id: WindowId,
        cx: &AppContext,
    ) -> (u32, u32) {
        let Some(session) = self.windows.get(&window_id) else {
            return (0, 0);
        };
        let Some(node_id) = session
            .targets
            .mounted_node_id(cx.world(), crate::target_ids::FILES_EDITOR)
        else {
            return (0, 0);
        };
        let entity =
            nana_ui::runtime::Entity::<nana_ui::runtime::TextArea>::from_stable_id(node_id);
        cx.read(entity, |ta| {
            let offset = ta.state.selection.focus.min(ta.state.value.len());
            crate::panels::files_view::byte_offset_to_lsp_position(ta.state.value.as_ref(), offset)
        })
        .unwrap_or((0, 0))
    }

    pub(super) fn lsp_goto_definition_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
        character: u32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let editor_text = editor_text(store, &trimmed);
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let res = WorkspaceSandbox::new(&root)
                    .map_err(|e| e.to_string())
                    .and_then(|sandbox| {
                        lsp_manager
                            .definition(&sandbox, &trimmed, editor_text.as_deref(), line, character)
                            .map_err(|e| e.to_string())
                    })
                    .map(|locs| {
                        locs.into_iter()
                            .map(|loc| lsp_location_to_row(&root, loc))
                            .collect::<Vec<_>>()
                    });
                let (locations, error) = match res {
                    Ok(locs) => (locs, None),
                    Err(err) => (Vec::new(), Some(err)),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::LspDefinitionLoaded {
                        project_id: active_project,
                        locations,
                        error,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let locations = WorkspaceSandbox::new(&root)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            .and_then(|sandbox| {
                lsp_manager
                    .definition(&sandbox, &trimmed, editor_text.as_deref(), line, character)
                    .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            })?
            .into_iter()
            .map(|loc| lsp_location_to_row(&root, loc))
            .collect();
        self.handle_lsp_definition_loaded(window_id, cx, context, &active_project, locations, None)
    }

    pub(super) fn handle_lsp_definition_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        project_id: &str,
        locations: Vec<LspLocationRow>,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if active_workspace_id(store) != project_id {
            return Ok(());
        }
        if let Some(err) = error {
            self.show_toast(store, "warning", format!("转到定义不可用：{err}"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        if locations.is_empty() {
            self.show_toast(store, "info", String::from("未找到符号定义"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        if locations.len() == 1 {
            let loc = &locations[0];
            return self.open_workspace_file_at_with_ctx(
                window_id,
                cx,
                context,
                &loc.path,
                loc.line.saturating_add(1),
                loc.character.saturating_add(1),
            );
        }
        store
            .tools()
            .files()
            .lsp_references_query()
            .set(format!("定义候选 ({})", locations.len()));
        store.tools().files().lsp_references().set(locations);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn lsp_hover_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
        character: u32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let location_label = format!("{trimmed}:{}:{}", line + 1, character + 1);
        let editor_text = editor_text(store, &trimmed);
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let res = WorkspaceSandbox::new(&root)
                    .map_err(|e| e.to_string())
                    .and_then(|sandbox| {
                        lsp_manager
                            .hover(&sandbox, &trimmed, editor_text.as_deref(), line, character)
                            .map_err(|e| e.to_string())
                    });
                let (contents, error) = match res {
                    Ok(Some(hover)) => (hover.contents, None),
                    Ok(None) => (String::new(), None),
                    Err(err) => (String::new(), Some(err)),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::LspHoverLoaded {
                        project_id: active_project,
                        location_label,
                        contents,
                        error,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let hover = WorkspaceSandbox::new(&root)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            .and_then(|sandbox| {
                lsp_manager
                    .hover(&sandbox, &trimmed, editor_text.as_deref(), line, character)
                    .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            })?;
        let contents = hover.map(|h| h.contents).unwrap_or_default();
        self.handle_lsp_hover_loaded(
            window_id,
            cx,
            &active_project,
            location_label,
            contents,
            None,
        )
    }

    pub(super) fn handle_lsp_hover_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        location_label: String,
        contents: String,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if active_workspace_id(store) != project_id {
            return Ok(());
        }
        if let Some(err) = error {
            self.show_toast(store, "warning", format!("悬停文档不可用：{err}"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        if contents.trim().is_empty() {
            self.show_toast(store, "info", String::from("当前光标位置暂无悬停说明"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        store
            .tools()
            .files()
            .lsp_hover_location()
            .set(location_label);
        store.tools().files().lsp_hover_contents().set(contents);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn lsp_find_references_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
        character: u32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let query_label = format!("{trimmed}:{}:{}", line + 1, character + 1);
        let editor_text = editor_text(store, &trimmed);
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let res = WorkspaceSandbox::new(&root)
                    .map_err(|e| e.to_string())
                    .and_then(|sandbox| {
                        lsp_manager
                            .references(
                                &sandbox,
                                &trimmed,
                                editor_text.as_deref(),
                                line,
                                character,
                                true,
                            )
                            .map_err(|e| e.to_string())
                    })
                    .map(|locs| {
                        locs.into_iter()
                            .map(|loc| lsp_location_to_row(&root, loc))
                            .collect::<Vec<_>>()
                    });
                let (locations, error) = match res {
                    Ok(locs) => (locs, None),
                    Err(err) => (Vec::new(), Some(err)),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::LspReferencesLoaded {
                        project_id: active_project,
                        query_label,
                        locations,
                        error,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let locations = WorkspaceSandbox::new(&root)
            .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            .and_then(|sandbox| {
                lsp_manager
                    .references(
                        &sandbox,
                        &trimmed,
                        editor_text.as_deref(),
                        line,
                        character,
                        true,
                    )
                    .map_err(|e| DesktopError::Harness(HarnessError::Agent(e.to_string())))
            })?
            .into_iter()
            .map(|loc| lsp_location_to_row(&root, loc))
            .collect();
        self.handle_lsp_references_loaded(
            window_id,
            cx,
            &active_project,
            query_label,
            locations,
            None,
        )
    }

    pub(super) fn handle_lsp_references_loaded(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        project_id: &str,
        query_label: String,
        locations: Vec<LspLocationRow>,
        error: Option<String>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if active_workspace_id(store) != project_id {
            return Ok(());
        }
        if let Some(err) = error {
            self.show_toast(store, "warning", format!("查找引用不可用：{err}"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        if locations.is_empty() {
            self.show_toast(store, "info", String::from("未找到引用位置"));
            cx.flush_reactive()?;
            self.sync_window_toast(window_id, cx)?;
            return Ok(());
        }
        store
            .tools()
            .files()
            .lsp_references_query()
            .set(format!("{query_label} · {} 处引用", locations.len()));
        store.tools().files().lsp_references().set(locations);
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn lsp_refresh_diagnostics_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let (status_label, diagnostics) = match WorkspaceSandbox::new(&root) {
                    Ok(sandbox) => (
                        describe_lsp_status(&lsp_manager, &sandbox, &trimmed),
                        collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &trimmed, false),
                    ),
                    Err(_) => (String::from("语言服务：未配置"), None),
                };
                dispatch_ctx.dispatch(
                    CodingMsg::LspStatusUpdated {
                        project_id: active_project,
                        rel_path: trimmed,
                        status_label,
                        diagnostics,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
            store
                .tools()
                .files()
                .lsp_status_label()
                .set(describe_lsp_status(&lsp_manager, &sandbox, &trimmed));
            if let Some(rows) = collect_lsp_diagnostic_rows(&lsp_manager, &sandbox, &trimmed, false)
            {
                store.tools().files().lsp_diagnostics().set(rows);
            }
        }
        cx.flush_reactive()?;
        Ok(())
    }

    pub(super) fn show_lsp_diagnostics(
        &self,
        window_id: WindowId,
        cx: &mut AppContext,
        path: &str,
        diagnostics: Vec<LspDiagnosticRow>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let shown = session.store.tools().files().lsp_diagnostics();
        let path = path.trim().replace('\\', "/");
        let current = shown.get_untracked();
        let mut merged = current.clone();
        merged.retain(|row| row.path.trim().replace('\\', "/") != path);
        merged.extend(diagnostics);
        merged.truncate(200);
        if merged != current {
            shown.set(merged);
            cx.flush_reactive()?;
        }
        Ok(())
    }

    pub(in crate::app) fn sync_active_buffer_to_lsp(
        &mut self,
        window_id: WindowId,
        _cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        if store
            .tools()
            .files()
            .selected_file_readonly()
            .get_untracked()
            || store
                .tools()
                .files()
                .selected_file_is_image()
                .get_untracked()
        {
            return Ok(());
        }
        let rel_path = store.tools().files().selected_file_path().get_untracked();
        if rel_path.trim().is_empty() {
            return Ok(());
        }
        let content = store
            .tools()
            .files()
            .selected_file_content()
            .get_untracked();
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
                    let _ = lsp_manager.notify_document_changed(&sandbox, &rel_path, &content);
                    if let Ok(diags) = lsp_manager.diagnostics_with_content(
                        &sandbox,
                        Some(&rel_path),
                        Some(&content),
                    ) {
                        let rows = diags
                            .into_iter()
                            .flat_map(lsp_file_diagnostics_to_rows)
                            .collect();
                        dispatch_ctx.dispatch(
                            CodingMsg::LspDiagnosticsPushed {
                                path: rel_path,
                                diagnostics: rows,
                            }
                            .into(),
                        );
                    }
                }
            });
        } else if let Ok(sandbox) = WorkspaceSandbox::new(&root) {
            let _ = lsp_manager.notify_document_changed(&sandbox, &rel_path, &content);
        }
        Ok(())
    }

    pub(super) fn lsp_completion_with_ctx(
        &mut self,
        window_id: WindowId,
        cx: &mut AppContext,
        context: Option<&RuntimeProgramContext<DesktopMessage>>,
        path: &str,
        line: u32,
        character: u32,
    ) -> Result<(), DesktopError> {
        let Some(session) = self.windows.get(&window_id) else {
            return Ok(());
        };
        let store = session.store;
        let active_project = active_workspace_id(store);
        let trimmed = path.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return Ok(());
        }
        let Some(root) = self.active_workspace_root(store)? else {
            return Ok(());
        };
        let editor_text = editor_text(store, &trimmed);
        let lsp_manager = self.harness_read().lsp_manager();
        if let Some(dispatch_ctx) = self.dispatch_context_for(window_id, context) {
            std::thread::spawn(move || {
                let items = WorkspaceSandbox::new(&root)
                    .ok()
                    .and_then(|sandbox| {
                        lsp_manager
                            .completion(&sandbox, &trimmed, editor_text.as_deref(), line, character)
                            .ok()
                    })
                    .unwrap_or_default()
                    .into_iter()
                    .take(24)
                    .map(|item| LspCompletionOptionRow {
                        label: item.label,
                        detail: item.detail.unwrap_or_default(),
                        kind: lsp_completion_kind_label(item.kind),
                        insert_text: item.insert_text.unwrap_or_default(),
                    })
                    .collect();
                dispatch_ctx.dispatch(
                    CodingMsg::LspCompletionsLoaded {
                        project_id: active_project,
                        path: trimmed,
                        items,
                    }
                    .into(),
                );
            });
            return Ok(());
        }
        let items: Vec<LspCompletionOptionRow> = WorkspaceSandbox::new(&root)
            .ok()
            .and_then(|sandbox| {
                lsp_manager
                    .completion(&sandbox, &trimmed, editor_text.as_deref(), line, character)
                    .ok()
            })
            .unwrap_or_default()
            .into_iter()
            .take(24)
            .map(|item| LspCompletionOptionRow {
                label: item.label,
                detail: item.detail.unwrap_or_default(),
                kind: lsp_completion_kind_label(item.kind),
                insert_text: item.insert_text.unwrap_or_default(),
            })
            .collect();
        store.tools().files().lsp_completions_path().set(trimmed);
        store.tools().files().lsp_completions().set(items);
        cx.flush_reactive()?;
        Ok(())
    }
}

pub(in crate::app) fn describe_lsp_status(
    lsp_manager: &lilia_harness::LspManager,
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
) -> String {
    let Ok(resolved) = sandbox.resolve_existing(rel_path) else {
        return String::from("语言服务：未配置");
    };
    let Some(cfg) = lsp_manager.config_for_path(&resolved) else {
        return String::from("语言服务：未配置");
    };
    if !cfg.enabled {
        return format!("语言服务：已禁用 ({})", cfg.language_id);
    }
    if lsp_manager.has_active_client_for_path(sandbox, rel_path) {
        format!("语言服务：已连接 ({})", cfg.language_id)
    } else {
        format!("语言服务：就绪 ({})", cfg.language_id)
    }
}

pub(super) fn lsp_location_to_row(root: &Path, loc: lilia_harness::LspLocation) -> LspLocationRow {
    let raw_path = loc.path.unwrap_or_else(|| loc.uri.clone());
    let norm_root = root.to_string_lossy().replace('\\', "/");
    let norm_raw = raw_path.replace('\\', "/");
    let rel_or_raw = norm_raw
        .strip_prefix(&norm_root)
        .map(|s| s.trim_start_matches('/').to_owned())
        .unwrap_or(norm_raw);
    let line = loc.range.start.line;
    let character = loc.range.start.character;
    let preview = format!("{rel_or_raw}:{}:{}", line + 1, character + 1);
    LspLocationRow {
        path: rel_or_raw,
        line,
        character,
        preview,
    }
}

/// The text of `path` as the editor shows it, when that is the file being edited.
fn editor_text(store: Store<WorkbenchStore>, path: &str) -> Option<String> {
    let files = store.tools().files();
    (files.selected_file_path().get_untracked() == path)
        .then(|| files.selected_file_content().get_untracked())
}

pub(in crate::app) fn collect_lsp_diagnostic_rows(
    lsp_manager: &lilia_harness::LspManager,
    sandbox: &WorkspaceSandbox,
    rel_path: &str,
    notify_saved: bool,
) -> Option<Vec<LspDiagnosticRow>> {
    if notify_saved {
        let _ = lsp_manager.notify_document_saved(sandbox, rel_path);
    }
    if lsp_manager.diagnostics(sandbox, Some(rel_path)).is_err() {
        return None;
    }
    let mut files = lsp_manager.diagnostics(sandbox, None).ok()?;
    let norm_rel = rel_path.trim().replace('\\', "/");
    files.sort_by_key(|f| {
        let p = f
            .path
            .as_deref()
            .unwrap_or(&f.uri)
            .trim()
            .replace('\\', "/");
        !p.ends_with(&norm_rel)
    });
    let mut rows = Vec::new();
    for file in files {
        rows.extend(lsp_file_diagnostics_to_rows(file));
        if rows.len() >= 200 {
            rows.truncate(200);
            return Some(rows);
        }
    }
    Some(rows)
}

pub(in crate::app) fn lsp_file_diagnostics_to_rows(
    file: lilia_harness::LspFileDiagnostics,
) -> Vec<LspDiagnosticRow> {
    let path_label = file.path.unwrap_or_else(|| file.uri.clone());
    file.diagnostics
        .into_iter()
        .take(200)
        .map(|diag| {
            let severity = match diag.severity {
                Some(1) => String::from("错误"),
                Some(2) => String::from("警告"),
                Some(3) => String::from("提示"),
                _ => String::from("建议"),
            };
            LspDiagnosticRow {
                path: path_label.clone(),
                line: diag.range.start.line.saturating_add(1),
                character: diag.range.start.character.saturating_add(1),
                end_line: diag.range.end.line.saturating_add(1),
                end_character: diag.range.end.character.saturating_add(1),
                severity,
                message: diag.message,
            }
        })
        .collect()
}

pub(in crate::app) fn compute_file_outline_rows(
    rel_path: &str,
    content: &str,
) -> Vec<FileOutlineRow> {
    lilia_harness::extract_file_outline(rel_path, content)
        .into_iter()
        .take(32)
        .map(|entry| FileOutlineRow {
            name: entry.name,
            kind: format!("{:?}", entry.kind),
            line: entry.line.max(1) as u32,
        })
        .collect()
}

pub(super) fn lsp_completion_kind_label(kind: Option<u32>) -> String {
    match kind {
        Some(2 | 3) => String::from("函数"),
        Some(5 | 6) => String::from("变量"),
        Some(7 | 22 | 23) => String::from("类型"),
        Some(8) => String::from("接口"),
        Some(9) => String::from("模块"),
        Some(10) => String::from("属性"),
        Some(13 | 20) => String::from("枚举"),
        Some(14) => String::from("关键字"),
        _ => String::from("补全"),
    }
}
