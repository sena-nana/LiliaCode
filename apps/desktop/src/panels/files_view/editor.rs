use super::lsp::{diagnostic_paths_match, map_lsp_diagnostics_for_file};
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
enum EditorJumpTarget {
    MatchIndex { index: usize, seq: u64 },
    LineCol { line: u32, character: u32, seq: u64 },
}

impl EditorJumpTarget {
    fn seq(&self) -> u64 {
        match *self {
            Self::MatchIndex { seq, .. } | Self::LineCol { seq, .. } => seq,
        }
    }
}

pub(super) fn build_file_editor(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let find_query = signal(String::new());
    let find_replacement = signal(String::new());
    let find_expanded = signal(false);
    let find_match_index = signal(0usize);
    let editor_jump = signal(None::<EditorJumpTarget>);
    let pending_file_jump = signal(None::<(String, u32, u32)>);
    let jump_seq = signal(0u64);
    let dispatcher = use_context::<DesktopDispatcher>();

    let open_tabs_strip = when(
        move || !tools.files().open_files().is_empty(),
        move || {
            widget(
                ScrollView::new(ScrollAxes::Horizontal)
                    .label("已打开文件标签")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.flex_shrink = Some(0.0);
                    }),
            )
            .children(
                tools
                    .files()
                    .open_files()
                    .keyed(|tab| tab.path.clone())
                    .each(move |tab| {
                        let tab_path = tab.path().get_untracked();
                        let activate_path = tab_path.clone();
                        let close_path = tab_path.clone();
                        let active_check = tab_path.clone();
                        let base_name = tab_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(tab_path.as_str())
                            .to_owned();
                        let target_id = target_ids::files_tab_target_id(&tab_path);
                        bind_target_dynamic(
                            widget(FileTab::new(base_name.clone()).close_label("关闭标签"))
                                .bind(move |ft| {
                                    let dirty = tab.dirty().get();
                                    let conflict = tab.conflict_detected().get();
                                    let mut label = base_name.clone();
                                    if dirty {
                                        label.push_str(" *");
                                    }
                                    if conflict {
                                        label.push_str(" !");
                                    }
                                    ft.label = Arc::from(label);
                                    ft.selected =
                                        tools.files().selected_file_path().get() == active_check;
                                })
                                .on_cx(move |_, event: &FileTabEvent, cx| match event {
                                    FileTabEvent::Activate => {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::ActivateWorkspaceTab(activate_path.clone()),
                                        ));
                                    }
                                    FileTabEvent::Close => {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::CloseWorkspaceTab(close_path.clone()),
                                        ));
                                    }
                                }),
                            target_id,
                        )
                    })
                    .container(widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xxs)
                            .padding_step(SpacingStep::Md, SpacingStep::Xxs)
                            .align(AlignSpec::Center),
                    )),
            )
        },
    );

    let dirty_tab_confirm_banner = when(
        move || !tools.files().pending_close_dirty_tab().get().is_empty(),
        move || {
            let pending_path = tools.files().pending_close_dirty_tab().get();
            let save_path = pending_path.clone();
            let discard_path = pending_path.clone();
            let actions = widget(
                Stack::row(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .align(AlignSpec::Center),
            )
            .children((
                bind_target(
                    widget(
                        Button::new("取消")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::CancelCloseDirtyTab,
                        ));
                    }),
                    target_ids::FILES_DIRTY_TAB_CANCEL,
                ),
                bind_target(
                    widget(
                        Button::new("放弃更改")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ConfirmCloseDirtyTab {
                                path: discard_path.clone(),
                                save: false,
                            },
                        ));
                    }),
                    target_ids::FILES_DIRTY_TAB_DISCARD,
                ),
                bind_target(
                    widget(
                        Button::new("保存并关闭")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ConfirmCloseDirtyTab {
                                path: save_path.clone(),
                                save: true,
                            },
                        ));
                    }),
                    target_ids::FILES_DIRTY_TAB_SAVE,
                ),
            ));
            widget(
                Stack::row(0.0)
                    .padding_step(PANEL_INSET_X, SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                callout(
                    tabler::ALERT_TRIANGLE,
                    StatusTone::Warning,
                    format!("文件 {} 有未保存的修改", display_path(&pending_path, false)),
                )
                .actions(actions),
            )
        },
    );

    let disk_conflict_banner = when(
        move || tools.files().selected_file_disk_conflict().get(),
        move || {
            let active = tools.files().selected_file_path().get();
            let reload_path = active.clone();
            let overwrite_path = active;
            let actions = widget(
                Stack::row(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .align(AlignSpec::Center),
            )
            .children((
                bind_target(
                    widget(
                        Button::new("加载最新")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ResolveWorkspaceFileConflict {
                                path: reload_path.clone(),
                                overwrite: false,
                            },
                        ));
                    }),
                    target_ids::FILES_CONFLICT_RELOAD,
                ),
                bind_target(
                    widget(
                        Button::new("保留并覆盖")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ResolveWorkspaceFileConflict {
                                path: overwrite_path.clone(),
                                overwrite: true,
                            },
                        ));
                    }),
                    target_ids::FILES_CONFLICT_OVERWRITE,
                ),
            ));
            widget(
                Stack::row(0.0)
                    .padding_step(PANEL_INSET_X, SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                callout(
                    tabler::ALERT_TRIANGLE,
                    StatusTone::Warning,
                    "磁盘文件已更新：外部修改与当前未保存草稿存在差异",
                )
                .actions(actions),
            )
        },
    );

    let body = dynamic(
        move || {
            (
                tools.files().selected_file_path().get(),
                tools.files().selected_file_readonly().get(),
                tools.files().selected_file_truncated().get(),
                tools.files().selected_file_language().get(),
                tools.files().selected_file_is_image().get(),
            )
        },
        move |(selected_path, readonly, truncated, language, is_image)| {
            if selected_path.is_empty() {
                return widget(centered_empty_slot())
                    .children(
                        empty_state("选择文件查看或编辑")
                            .message(Some(Arc::from("在文件列表中点选文件即可预览或修改。")))
                            .compact(true),
                    )
                    .into_any();
            }

            find_match_index.set(0);
            if let Some((target_path, line, character)) = pending_file_jump.get_untracked()
                && diagnostic_paths_match(&target_path, selected_path)
            {
                pending_file_jump.set(None);
                let seq = jump_seq.get_untracked().wrapping_add(1);
                jump_seq.set(seq);
                editor_jump.set(Some(EditorJumpTarget::LineCol {
                    line,
                    character,
                    seq,
                }));
            } else {
                editor_jump.set(None);
            }

            let delete_target = selected_path.clone();
            let rename_target = selected_path.clone();
            let reveal_target = selected_path.clone();
            let lsp_def_path = selected_path.clone();
            let lsp_hover_path = selected_path.clone();
            let lsp_refs_path = selected_path.clone();
            let lsp_diag_path = selected_path.clone();
            let editor_ref = node_ref();
            let lang_label = language.clone();
            let can_lsp = !*is_image && !*truncated;
            let file_identity_group = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(140.0)),
            )
            .children((
                widget(PathText::new(display_path(selected_path, false)))
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
                (!lang_label.is_empty()).then(|| {
                    status_badge(Arc::<str>::from(lang_label))
                        .tone(StatusTone::Neutral)
                        .compact(true)
                }),
                when(
                    move || tools.files().selected_file_dirty().get(),
                    || {
                        status_badge("未保存")
                            .tone(StatusTone::Warning)
                            .compact(true)
                    },
                ),
                when(
                    move || tools.files().selected_file_truncated().get(),
                    || {
                        status_badge("只读（文件过大已截断）")
                            .tone(StatusTone::Warning)
                            .compact(true)
                    },
                ),
            ));

            let file_tools_group = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                bind_target(
                    status_badge(move || Arc::<str>::from(tools.files().lsp_status_label().get()))
                        .tone(move || {
                            let s = tools.files().lsp_status_label().get();
                            if s.contains("已连接") {
                                StatusTone::Success
                            } else if s.contains("就绪") {
                                StatusTone::Info
                            } else {
                                StatusTone::Neutral
                            }
                        })
                        .compact(true),
                    target_ids::FILES_LSP_STATUS,
                ),
                can_lsp.then(|| {
                    widget(
                        ActionMenu::new()
                            .trigger_tool(tabler::CODE, "LSP", ButtonKind::Subtle)
                            .accessible_name("代码智能辅助操作 (LSP)")
                            .placement(PopoverPlacement::Bottom)
                            .alignment(PopoverAlignment::End),
                    )
                    .children((
                        bind_target(
                            widget(
                                ActionMenuItem::new("转到定义 (F12)").leading(tabler::ARROW_RIGHT),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::LspGotoDefinition {
                                        path: lsp_def_path.clone(),
                                        cursor: None,
                                    },
                                ));
                            }),
                            target_ids::FILES_LSP_DEFINITION,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("类型悬停信息").leading(tabler::INFO_CIRCLE),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::LspHover {
                                        path: lsp_hover_path.clone(),
                                        cursor: None,
                                    },
                                ));
                            }),
                            target_ids::FILES_LSP_HOVER,
                        ),
                        bind_target(
                            widget(ActionMenuItem::new("查找引用").leading(tabler::SEARCH)).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::LspFindReferences {
                                            path: lsp_refs_path.clone(),
                                            cursor: None,
                                        },
                                    ));
                                },
                            ),
                            target_ids::FILES_LSP_REFERENCES,
                        ),
                        bind_target(
                            widget(ActionMenuItem::new("刷新诊断").leading(tabler::REFRESH)).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::LspRefreshDiagnostics(lsp_diag_path.clone()),
                                    ));
                                },
                            ),
                            target_ids::FILES_LSP_REFRESH_DIAGS,
                        ),
                    ))
                }),
                (!*readonly && !*truncated).then(|| {
                    bind_target(
                        widget(
                            Button::new("保存")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small)
                                .icon(tabler::DEVICE_FLOPPY),
                        )
                        .disabled(move || !tools.files().selected_file_dirty().get())
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::SaveWorkspaceFile,
                            ));
                        }),
                        target_ids::FILES_SAVE,
                    )
                }),
                bind_target(
                    widget(
                        IconButton::new(tabler::FOLDER_OPEN, "在文件管理器中显示")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small)
                            .with_tooltip("在文件管理器中显示"),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::RevealInFileManager(reveal_target.clone()),
                        ));
                    }),
                    target_ids::FILES_REVEAL_IN_FM,
                ),
                bind_target(
                    widget(
                        IconButton::new(tabler::PENCIL, "重命名文件")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small)
                            .with_tooltip("重命名文件"),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::StartRenameWorkspacePath(rename_target.clone()),
                        ));
                    }),
                    target_ids::FILES_RENAME,
                ),
                bind_target(
                    widget(
                        IconButton::new(tabler::TRASH, "删除文件")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small)
                            .with_tooltip("删除文件"),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::RequestConfirm(PendingConfirmAction::DeleteWorkspaceFile(
                                delete_target.clone(),
                            )),
                        ));
                    }),
                    target_ids::FILES_DELETE,
                ),
            ));

            let editor_header = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .justify(JustifySpec::SpaceBetween)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.overflow_x = OverflowSpec::Hidden;
                    }),
            )
            .children((file_identity_group, file_tools_group));

            let ext = selected_path.rsplit('.').next().unwrap_or("");
            let code_editing = CodeEditing::for_extension(ext);
            let outline_strip = when(
                move || !tools.files().selected_file_outline().is_empty(),
                move || {
                    let outline_items = tools.files().selected_file_outline().get();
                    let outline_path = tools.files().selected_file_path().get_untracked();
                    let chips: Vec<_> = outline_items
                        .into_iter()
                        .take(16)
                        .map(|sym| {
                            let jump_path = outline_path.clone();
                            let jump_line = sym.line;
                            let chip_label = format!("{} · {}", sym.name, sym.line);
                            widget(
                                Button::new(chip_label)
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::OpenWorkspaceFileAt {
                                        path: jump_path.clone(),
                                        line: jump_line,
                                        character: 1,
                                    },
                                ));
                            })
                        })
                        .collect();
                    widget(horizontal_scroll_strip("文件大纲")).children(
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xxs)
                                .padding_step(SpacingStep::Sm, SpacingStep::Xxs)
                                .align(AlignSpec::Center),
                        )
                        .children(chips),
                    )
                },
            );
            let content_body = if *is_image {
                let image_view = when(
                    move || !tools.files().selected_file_image_slot().get().is_empty(),
                    move || {
                        bind_target(
                            host_surface(move || {
                                TextureSlotName::from(
                                    tools.files().selected_file_image_slot().get(),
                                )
                            })
                            .fit(ContentFit::Contain)
                            .texture_size(move || tools.files().selected_file_image_size().get())
                            .accessibility_role(AccessibilityRole::Region)
                            .label(Some(Arc::from("工作区图片预览")))
                            .width(LengthSpec::Fill)
                            .height(LengthSpec::Fill)
                            .min_width(LengthSpec::Px(0.0))
                            .min_height(LengthSpec::Px(space::XXXL * 14.0)),
                            target_ids::FILES_IMAGE_PREVIEW,
                        )
                    },
                );
                let dim_caption = widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .truncating(),
                )
                .min_width(LengthSpec::Px(0.0))
                .value(move || {
                    match tools.files().selected_file_image_size().get() {
                        Some([w, h]) => format!("图片尺寸：{w} × {h} 像素"),
                        None => String::from("正在解码图片..."),
                    }
                });
                widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((
                    widget(
                        Stack::fill_column(0.0)
                            .surface(SemanticColorRole::Subtle)
                            .border(SemanticColorRole::BorderSoft, HAIRLINE)
                            .radius(RadiusTier::Lg)
                            .min_width(LengthSpec::Px(0.0))
                            .min_height(LengthSpec::Px(space::XXXL * 14.0))
                            .with_layout(|layout| {
                                layout.overflow_x = OverflowSpec::Hidden;
                                layout.overflow_y = OverflowSpec::Hidden;
                            }),
                    )
                    .children(image_view),
                    dim_caption,
                ))
                .into_any()
            } else {
                let is_readonly = *readonly || *truncated;
                let mut editor =
                    TextArea::new(tools.files().selected_file_content().get_untracked())
                        .accessible_name(if is_readonly {
                            "文件内容只读预览"
                        } else {
                            "文件内容编辑器"
                        })
                        .read_only(is_readonly)
                        .line_numbers(true)
                        .code_editor(true)
                        .code_editing(Some(code_editing))
                        .occurrence_highlight(true);
                if !language.is_empty() {
                    editor.highlight = Some(HighlightRequest::highlight(language.as_str()));
                }
                {
                    let layout = editor.style.layout_mut();
                    layout.width = Some(LengthSpec::Fill);
                    layout.height = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(space::XXXL * 14.0));
                    layout.flex_grow = Some(1.0);
                    layout.flex_shrink = Some(1.0);
                    layout.text_ext.font_family = Some(String::from("monospace"));
                }

                let mut last_find_open_seq = tools.files().files_find_open_seq().get_untracked();
                let mut find_bar_widget = FindReplaceBar::new().read_only(is_readonly);
                {
                    let layout = find_bar_widget.style.layout_mut();
                    layout.display = Some(DisplaySpec::Flex);
                    layout.align_items = AlignSpec::Start;
                }
                let find_bar = bind_target(
                    widget(find_bar_widget)
                        .bind(move |bar| {
                            let next_open_seq = tools.files().files_find_open_seq().get();
                            if next_open_seq != last_find_open_seq {
                                last_find_open_seq = next_open_seq;
                                find_expanded.set(true);
                            }
                            let query = find_query.get();
                            let replacement = find_replacement.get();
                            let expanded = find_expanded.get();
                            let current_idx = find_match_index.get();
                            bar.read_only = is_readonly;
                            bar.expanded = expanded;
                            bar.query = query.clone();
                            bar.replacement = replacement;
                            bar.feedback = if !expanded || query.is_empty() {
                                Arc::from("")
                            } else {
                                let count = tools.files().selected_file_content().with(|content| {
                                    find_matches(content, &query, TextSearchOptions::default())
                                        .len()
                                });
                                if count == 0 {
                                    Arc::from("无匹配")
                                } else {
                                    Arc::from(format!(
                                        "第 {} / {} 处",
                                        current_idx.min(count - 1) + 1,
                                        count
                                    ))
                                }
                            };
                        })
                        .on_cx(move |_, event: &FindReplaceEvent, cx| match event {
                            FindReplaceEvent::Expanded(open) => {
                                find_expanded.set(*open);
                            }
                            FindReplaceEvent::QueryChanged(q) => {
                                find_query.set(q.clone());
                                find_match_index.set(0);
                                if !q.is_empty() {
                                    let seq = jump_seq.get_untracked().wrapping_add(1);
                                    jump_seq.set(seq);
                                    editor_jump
                                        .set(Some(EditorJumpTarget::MatchIndex { index: 0, seq }));
                                }
                            }
                            FindReplaceEvent::ReplacementChanged(r) => {
                                find_replacement.set(r.clone());
                            }
                            FindReplaceEvent::Next | FindReplaceEvent::Previous => {
                                let query = find_query.get_untracked();
                                if query.is_empty() {
                                    return;
                                }
                                let forward = matches!(event, FindReplaceEvent::Next);
                                let count = tools.files().selected_file_content().with(|content| {
                                    find_matches(content, &query, TextSearchOptions::default())
                                        .len()
                                });
                                if count == 0 {
                                    return;
                                }
                                let cur = find_match_index.get_untracked().min(count - 1);
                                let next_idx = if forward {
                                    (cur + 1) % count
                                } else if cur == 0 {
                                    count - 1
                                } else {
                                    cur - 1
                                };
                                find_match_index.set(next_idx);
                                let seq = jump_seq.get_untracked().wrapping_add(1);
                                jump_seq.set(seq);
                                editor_jump.set(Some(EditorJumpTarget::MatchIndex {
                                    index: next_idx,
                                    seq,
                                }));
                            }
                            FindReplaceEvent::Replace => {
                                if is_readonly {
                                    return;
                                }
                                let query = find_query.get_untracked();
                                if query.is_empty() {
                                    return;
                                }
                                let replacement = find_replacement.get_untracked();
                                let replaced =
                                    tools.files().selected_file_content().with(|content| {
                                        let matches = find_matches(
                                            content,
                                            &query,
                                            TextSearchOptions::default(),
                                        );
                                        if matches.is_empty() {
                                            return None;
                                        }
                                        let cur =
                                            find_match_index.get_untracked().min(matches.len() - 1);
                                        let m = &matches[cur];
                                        let mut next = String::with_capacity(
                                            content.len() - (m.end - m.start) + replacement.len(),
                                        );
                                        next.push_str(&content[..m.start]);
                                        next.push_str(&replacement);
                                        next.push_str(&content[m.end..]);
                                        let next_count = find_matches(
                                            &next,
                                            &query,
                                            TextSearchOptions::default(),
                                        )
                                        .len();
                                        let next_idx = if next_count == 0 {
                                            0
                                        } else {
                                            cur.min(next_count - 1)
                                        };
                                        Some((next, next_idx, next_count > 0))
                                    });
                                if let Some((next_content, next_idx, has_more)) = replaced {
                                    find_match_index.set(next_idx);
                                    if has_more {
                                        let seq = jump_seq.get_untracked().wrapping_add(1);
                                        jump_seq.set(seq);
                                        editor_jump.set(Some(EditorJumpTarget::MatchIndex {
                                            index: next_idx,
                                            seq,
                                        }));
                                    }
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::ReplaceSelectedFileContent(next_content),
                                    ));
                                }
                            }
                            FindReplaceEvent::ReplaceAll => {
                                if is_readonly {
                                    return;
                                }
                                let query = find_query.get_untracked();
                                if query.is_empty() {
                                    return;
                                }
                                let replacement = find_replacement.get_untracked();
                                let replaced =
                                    tools.files().selected_file_content().with(|content| {
                                        let (next, count) = replace_all_matches(
                                            content,
                                            &query,
                                            &replacement,
                                            TextSearchOptions::default(),
                                        );
                                        (count > 0).then_some(next)
                                    });
                                if let Some(next_content) = replaced {
                                    find_match_index.set(0);
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::ReplaceSelectedFileContent(next_content),
                                    ));
                                }
                            }
                        }),
                    target_ids::FILES_FIND_REPLACE,
                );

                let diag_path = selected_path.clone();
                let mut last_jump_seq = 0u64;
                let mut last_store_jump_seq = 0u64;
                let bind_editor_state = move |ta: &mut TextArea| {
                    tools.files().selected_file_content().with(|_| ());
                    let next_diags = tools.files().lsp_diagnostics().with(|rows| {
                        map_lsp_diagnostics_for_file(&diag_path, ta.state.value.as_ref(), rows)
                    });
                    if ta.diagnostics.as_ref() != next_diags.as_ref() {
                        ta.diagnostics = next_diags;
                    }
                    let next_completions: Arc<[TextCompletion]> =
                        if tools.files().lsp_completions_path().get() == diag_path {
                            let caret = ta.state.selection.focus.min(ta.state.value.len());
                            let source = Arc::<str>::from(ta.state.value.as_str());
                            let word_start = source[..caret]
                                .char_indices()
                                .rev()
                                .take_while(|&(_, ch)| ch.is_alphanumeric() || ch == '_')
                                .last()
                                .map(|(idx, _)| idx)
                                .unwrap_or(caret);
                            let items: Vec<TextCompletion> = tools
                                .files()
                                .lsp_completions()
                                .get()
                                .into_iter()
                                .map(|opt| {
                                    let insert = if opt.insert_text.is_empty() {
                                        opt.label.clone()
                                    } else {
                                        opt.insert_text.clone()
                                    };
                                    let mut c = TextCompletion::new(opt.label, opt.kind);
                                    c.detail = opt.detail;
                                    c.edit = Some(TextCompletionEdit {
                                        snippet: None,
                                        variables: Default::default(),
                                        source: Arc::clone(&source),
                                        caret,
                                        range: word_start..caret,
                                        text: insert,
                                        additional: Vec::new(),
                                        stops: Vec::new(),
                                    });
                                    c
                                })
                                .collect();
                            Arc::from(items)
                        } else {
                            Arc::from([])
                        };
                    if ta.completions.len() != next_completions.len()
                        || !next_completions.is_empty()
                    {
                        ta.completions = next_completions;
                    }

                    let query = find_query.get();
                    let expanded = find_expanded.get();
                    let active_idx = find_match_index.get();
                    let next_matches: Arc<[TextMatchSpan]> = if expanded && !query.is_empty() {
                        let matches = find_matches(
                            ta.state.value.as_ref(),
                            &query,
                            TextSearchOptions::default(),
                        );
                        let clamped_idx = if matches.is_empty() {
                            0
                        } else {
                            active_idx.min(matches.len() - 1)
                        };
                        let spans: Vec<TextMatchSpan> = matches
                            .into_iter()
                            .enumerate()
                            .map(|(i, range)| {
                                let span = TextMatchSpan::new(range.start, range.end - range.start);
                                if i == clamped_idx {
                                    span.current()
                                } else {
                                    span
                                }
                            })
                            .collect();
                        Arc::from(spans)
                    } else {
                        Arc::from([])
                    };
                    if ta.match_spans.as_ref() != next_matches.as_ref() {
                        ta.match_spans = next_matches;
                    }

                    if let Some(target) = editor_jump.get()
                        && target.seq() != last_jump_seq
                    {
                        last_jump_seq = target.seq();
                        let text = ta.state.value.as_ref();
                        let selection = match target {
                            EditorJumpTarget::MatchIndex { index, .. } => {
                                let matches =
                                    find_matches(text, &query, TextSearchOptions::default());
                                matches
                                    .get(index)
                                    .map(|r| TextSelection::new(r.start, r.end))
                            }
                            EditorJumpTarget::LineCol {
                                line, character, ..
                            } => {
                                let (offset, len) =
                                    lsp_position_to_byte_span(text, line, character);
                                Some(TextSelection::new(offset, offset.saturating_add(len)))
                            }
                        };
                        if let Some(sel) = selection {
                            ta.state.selection = sel;
                            ta.state.normalize_selections();
                        }
                    }

                    if let Some((jump_path, line, col, seq)) =
                        tools.files().pending_editor_jump().get()
                        && seq != last_store_jump_seq
                        && diagnostic_paths_match(&jump_path, &diag_path)
                    {
                        last_store_jump_seq = seq;
                        let text = ta.state.value.as_ref();
                        let (offset, len) = lsp_position_to_byte_span(text, line, col);
                        ta.state.selection = TextSelection::new(offset, offset.saturating_add(len));
                        ta.state.normalize_selections();
                    }
                };

                let key_editor_ref = editor_ref;
                let key_dispatcher = dispatcher.clone();
                let key_path = selected_path.clone();
                on_mount(move |cx| {
                    let Some(id) = key_editor_ref.get_untracked() else {
                        return;
                    };
                    let entity = Entity::<TextArea>::from_stable_id(id);
                    let _ = cx.on_view_key(entity, move |ta, key: &KeyInput| {
                        if key.state == KeyState::Pressed {
                            let logical = key.logical.0.as_ref();
                            if logical == "F12" {
                                let offset = ta.state.selection.focus.min(ta.state.value.len());
                                let (line, character) =
                                    byte_offset_to_lsp_position(ta.state.value.as_ref(), offset);
                                if let Some(ref d) = key_dispatcher {
                                    d.dispatch(
                                        CodingMsg::LspGotoDefinition {
                                            path: key_path.clone(),
                                            cursor: Some((line, character)),
                                        }
                                        .into(),
                                    );
                                    return true;
                                }
                            } else if (key.modifiers.control || key.modifiers.meta)
                                && (logical == " " || logical.eq_ignore_ascii_case("space"))
                            {
                                let offset = ta.state.selection.focus.min(ta.state.value.len());
                                let (line, character) =
                                    byte_offset_to_lsp_position(ta.state.value.as_ref(), offset);
                                if let Some(ref d) = key_dispatcher {
                                    d.dispatch(
                                        CodingMsg::LspRequestCompletion {
                                            path: key_path.clone(),
                                            cursor: Some((line, character)),
                                        }
                                        .into(),
                                    );
                                    return true;
                                }
                            }
                        }
                        false
                    });
                });

                let editor_el = if is_readonly {
                    bind_target(
                        widget(editor)
                            .node_ref(editor_ref)
                            .value(tools.files().selected_file_content())
                            .bind(bind_editor_state),
                        target_ids::FILES_EDITOR,
                    )
                    .into_any()
                } else {
                    bind_target(
                        widget(editor)
                            .node_ref(editor_ref)
                            .model(tools.files().selected_file_content())
                            .bind(bind_editor_state)
                            .on_cx(|_, _: &TextChanged, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::MarkWorkspaceFileDirty,
                                ));
                            }),
                        target_ids::FILES_EDITOR,
                    )
                    .into_any()
                };

                let hover_bar = when(
                    move || !tools.files().lsp_hover_contents().get().trim().is_empty(),
                    move || {
                        widget(surface_item_card(SpacingStep::Xxs)).children((
                            widget(
                                Stack::bar(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .align(AlignSpec::Center)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    Text::new("")
                                        .role(TypeRole::Hint)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Accent)
                                        .truncating(),
                                )
                                .flex_shrink(1.0)
                                .min_width(LengthSpec::Px(0.0))
                                .value(move || {
                                    format!(
                                        "符号说明 · {}",
                                        tools.files().lsp_hover_location().get()
                                    )
                                }),
                                widget(Stack::spacer()),
                                widget(
                                    IconButton::tool(tabler::X, "关闭悬停说明")
                                        .kind(ButtonKind::Text),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::ClearLspHover,
                                    ));
                                }),
                            )),
                            widget(
                                ScrollView::new(ScrollAxes::Vertical)
                                    .label("悬停文档内容")
                                    .with_layout(|layout| {
                                        layout.width = Some(LengthSpec::Fill);
                                        layout.theme.max_height = Some(
                                            ThemeExpr::from(ThemeToken::Control(
                                                ControlSize::Large,
                                            ))
                                            .scaled(5.0),
                                        );
                                    }),
                            )
                            .children(
                                widget(
                                    Text::new("")
                                        .role(TypeRole::Meta)
                                        .color(SemanticColorRole::Text)
                                        .width(LengthSpec::Fill),
                                )
                                .value(move || tools.files().lsp_hover_contents().get()),
                            ),
                        ))
                    },
                );

                let refs_section = when(
                    move || !tools.files().lsp_references().is_empty(),
                    move || {
                        widget(surface_item_card(SpacingStep::Xs)).children((
                            widget(
                                Stack::bar(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .align(AlignSpec::Center)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    Text::new("")
                                        .role(TypeRole::Hint)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Text)
                                        .truncating(),
                                )
                                .flex_shrink(1.0)
                                .min_width(LengthSpec::Px(0.0))
                                .value(move || tools.files().lsp_references_query().get()),
                                widget(Stack::spacer()),
                                widget(
                                    IconButton::tool(tabler::X, "关闭引用列表")
                                        .kind(ButtonKind::Text),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::ClearLspReferences,
                                    ));
                                }),
                            )),
                            widget(
                                ScrollView::new(ScrollAxes::Vertical)
                                    .label("符号引用列表")
                                    .with_layout(|layout| {
                                        layout.width = Some(LengthSpec::Fill);
                                        layout.theme.max_height = Some(
                                            ThemeExpr::from(ThemeToken::Control(
                                                ControlSize::Large,
                                            ))
                                            .scaled(4.0),
                                        );
                                    }),
                            )
                            .children(
                                tools
                                    .files()
                                    .lsp_references()
                                    .keyed(|loc| {
                                        format!("{}:{}:{}", loc.path, loc.line, loc.character)
                                    })
                                    .each(move |loc| {
                                        let path = loc.path().get_untracked();
                                        let line = loc.line().get_untracked();
                                        let character = loc.character().get_untracked();
                                        let preview = loc.preview().get_untracked();
                                        let tid = format!(
                                            "{}{preview}",
                                            target_ids::FILES_LSP_REF_PREFIX
                                        );
                                        bind_target_dynamic(
                                            widget(
                                                ListItem::new(preview)
                                                    .role(ListItemRole::Button)
                                                    .size(ControlSize::Small),
                                            )
                                            .on_cx(
                                                move |_, _: &Activate, cx| {
                                                    cx.dispatch_program_all(DesktopMessage::from(
                                                        CodingMsg::OpenWorkspaceFileAt {
                                                            path: path.clone(),
                                                            line: line.saturating_add(1),
                                                            character: character.saturating_add(1),
                                                        },
                                                    ));
                                                },
                                            ),
                                            tid,
                                        )
                                    })
                                    .container(widget(
                                        Stack::column(0.0).gap_step(SpacingStep::Xxs),
                                    )),
                            ),
                        ))
                    },
                );

                widget(
                    Stack::fill_column(0.0)
                        .gap_step(SpacingStep::Sm)
                        .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((find_bar, editor_el, hover_bar, refs_section))
                .into_any()
            };

            let active_diag_path = selected_path.clone();
            let active_diag_path_for_rows = selected_path.clone();
            let diag_scroll = ScrollView::new(ScrollAxes::Vertical)
                .label("代码诊断列表")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.theme.max_height =
                        Some(ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(4.5));
                });

            let diagnostics_section = when(
                move || !tools.files().lsp_diagnostics().is_empty(),
                move || {
                    let path_for_header = active_diag_path.clone();
                    let path_for_list = active_diag_path_for_rows.clone();
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                            .surface(SemanticColorRole::Subtle)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("代码诊断")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Text)
                                    .nowrap(true),
                            )
                            .flex_shrink(0.0),
                            status_badge(move || {
                                let show_all = tools.files().files_show_all_diagnostics().get();
                                let active_path = path_for_header.clone();
                                tools.files().lsp_diagnostics().with(|rows| {
                                    let count = if show_all {
                                        rows.len()
                                    } else {
                                        rows.iter()
                                            .filter(|d| {
                                                diagnostic_paths_match(&d.path, &active_path)
                                            })
                                            .count()
                                    };
                                    Arc::from(format!("{count} 条"))
                                })
                            })
                            .tone(StatusTone::Neutral)
                            .compact(true),
                            widget(Stack::spacer()),
                            bind_target(
                                widget(
                                    Button::new("仅当前文件")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .label(move || {
                                    if tools.files().files_show_all_diagnostics().get() {
                                        String::from("仅看当前文件")
                                    } else {
                                        String::from("显示全部文件")
                                    }
                                })
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        let next = !tools
                                            .files()
                                            .files_show_all_diagnostics()
                                            .get_untracked();
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::SetFilesShowAllDiagnostics(next),
                                        ));
                                    },
                                ),
                                target_ids::FILES_DIAGNOSTICS_SCOPE,
                            ),
                        )),
                        widget(diag_scroll.clone()).children(
                            tools
                                .files()
                                .lsp_diagnostics()
                                .keyed(|d| {
                                    format!("{}:{}:{}:{}", d.path, d.line, d.character, d.message)
                                })
                                .each(move |diag| {
                                    let diag_file = diag.path().get_untracked();
                                    let diag_line = diag.line().get_untracked();
                                    let diag_char = diag.character().get_untracked();
                                    let diag_msg = diag.message().get_untracked();
                                    let row_key = format!("{diag_file}:{diag_line}:{diag_char}");
                                    let filter_path = path_for_list.clone();
                                    let visible_file = diag_file.clone();
                                    let click_file = diag_file.clone();
                                    let active_cmp_path = path_for_list.clone();

                                    let severity_badge = status_badge(move || {
                                        Arc::<str>::from(diag.severity().get())
                                    })
                                    .tone(move || match diag.severity().get().as_str() {
                                        "错误" => StatusTone::Danger,
                                        "警告" => StatusTone::Warning,
                                        _ => StatusTone::Info,
                                    })
                                    .compact(true);

                                    let label_text = format!(
                                        "{}:{}:{}  {}",
                                        display_path(&diag_file, false),
                                        diag_line,
                                        diag_char,
                                        diag_msg
                                    );

                                    bind_target(
                                        widget(
                                            ListItem::new(label_text.clone())
                                                .role(ListItemRole::Button)
                                                .size(ControlSize::Small)
                                                .with_tooltip(label_text),
                                        )
                                        .leading(severity_badge)
                                        .visible(move || {
                                            tools.files().files_show_all_diagnostics().get()
                                                || diagnostic_paths_match(
                                                    &visible_file,
                                                    &filter_path,
                                                )
                                        })
                                        .on_cx(
                                            move |_, _: &Activate, cx| {
                                                if diagnostic_paths_match(
                                                    &click_file,
                                                    &active_cmp_path,
                                                ) {
                                                    let seq =
                                                        jump_seq.get_untracked().wrapping_add(1);
                                                    jump_seq.set(seq);
                                                    editor_jump.set(Some(
                                                        EditorJumpTarget::LineCol {
                                                            line: diag_line,
                                                            character: diag_char,
                                                            seq,
                                                        },
                                                    ));
                                                    if let Some(id) = editor_ref.get_untracked() {
                                                        let doc = cx.document();
                                                        cx.mutations().request_focus(doc, Some(id));
                                                    }
                                                } else {
                                                    pending_file_jump.set(Some((
                                                        click_file.clone(),
                                                        diag_line,
                                                        diag_char,
                                                    )));
                                                    cx.dispatch_program_all(
                                                        crate::messages::DesktopMessage::from(
                                                            CodingMsg::SelectWorkspaceFile(
                                                                click_file.clone(),
                                                            ),
                                                        ),
                                                    );
                                                }
                                            },
                                        ),
                                        target_ids::files_diagnostic_target_id(&row_key),
                                    )
                                })
                                .container(widget(
                                    Stack::column(0.0)
                                        .gap_step(SpacingStep::Xxs)
                                        .min_width(LengthSpec::Px(0.0)),
                                )),
                        ),
                    ))
                },
            );

            widget(
                Stack::fill_column(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                editor_header,
                divider(),
                outline_strip,
                content_body,
                diagnostics_section,
            ))
            .into_any()
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        open_tabs_strip,
        dirty_tab_confirm_banner,
        disk_conflict_banner,
        body,
    ))
}
