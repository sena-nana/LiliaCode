use super::*;

pub(super) fn build_diff_detail_pane(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let files_detail_list = dynamic(
        move || {
            let view_staged = tools.git().diff_view_staged().get();
            let focus = shell.activity_focus_id().get();
            let untracked_focus = if !view_staged && !focus.is_empty() {
                tools
                    .git()
                    .git_entries()
                    .get()
                    .iter()
                    .any(|e| e.bucket == "Untracked" && e.path == focus)
                    .then(|| focus.clone())
            } else {
                None
            };
            let files = if view_staged {
                tools.git().staged_diff_files().get()
            } else {
                tools.git().diff_files().get()
            };
            (
                focus,
                untracked_focus,
                files,
                shell.diff_split_layout().get(),
                view_staged,
            )
        },
        move |(focus, untracked_focus, diff_files, is_split, view_staged)| {
            if let Some(untracked_path) = untracked_focus {
                return build_untracked_file_detail(store, untracked_path, *is_split).into_any();
            }

            if diff_files.is_empty() {
                let msg = if *view_staged {
                    "当前暂无已暂存差异；可在文件列表暂存文件或变更块。"
                } else {
                    "当前暂无未暂存差异；修改项目文件或点击右上角刷新即可查看差异。"
                };
                return empty_state(if *view_staged {
                    "暂无已暂存变更"
                } else {
                    "暂无未暂存变更"
                })
                .message(Some(Arc::from(msg)))
                .compact(true)
                .into_any();
            }

            let target = if focus.is_empty() {
                diff_files.first()
            } else {
                diff_files.iter().find(|file| file.path == *focus)
            };

            let Some(file) = target else {
                return empty_state("未找到聚焦文件的差异")
                    .message(Some(Arc::from("请选择其他变更文件查看差异。")))
                    .compact(true)
                    .into_any();
            };

            build_diff_file_detail(store, file, *is_split, *view_staged).into_any()
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Md)
            .padding_step(PANEL_INSET_X, SpacingStep::Lg)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || {
                if tools.git().diff_view_staged().get() {
                    tools.git().staged_diff_truncated().get()
                } else {
                    tools.git().git_diff_truncated().get()
                }
            },
            || {
                callout(
                    tabler::ALERT_TRIANGLE,
                    StatusTone::Warning,
                    "变更内容较长，已截断显示",
                )
                .trailing(
                    widget(
                        Button::new("加载完整差异")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(CodingMsg::ExpandFullDiff));
                    }),
                )
            },
        ),
        files_detail_list,
    ))
}

fn build_diff_detail_header(
    file_path: &str,
    view_staged: bool,
    badge_text: Arc<str>,
) -> impl IntoView {
    let open_path = file_path.to_owned();
    let file_action_path = file_path.to_owned();
    let file_discard_path = file_path.to_owned();
    let display = display_path(file_path, false);
    let mut path_style = NodeStyle::default();
    path_style.layout_mut().pointer_events = Some(PointerEventsSpec::None);

    let mut path_item = ListItem::new(display.clone())
        .role(ListItemRole::Button)
        .size(ControlSize::Small)
        .with_tooltip(display.clone());
    {
        let layout = path_item.style.layout_mut();
        layout.width = Some(LengthSpec::Shrink);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.flex_shrink = Some(1.0);
        layout.allow_shrink = true;
    }

    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .justify(JustifySpec::SpaceBetween)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.overflow_x = OverflowSpec::Hidden;
            }),
    )
    .children((
        widget(
            Stack::row(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .width(LengthSpec::Px(0.0))
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(140.0))
                .with_layout(|layout| {
                    layout.allow_shrink = true;
                }),
        )
        .children((
            bind_target(
                widget(path_item)
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .content(
                        widget(PathText::new(display).style(path_style))
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::OpenActivityDetail {
                                tab: WorkbenchTab::Files,
                                focus_id: None,
                            },
                        ));
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SelectWorkspaceFile(open_path.clone()),
                        ));
                    }),
                target_ids::DIFF_DETAIL_OPEN_FILE,
            ),
            widget(
                Text::new(badge_text.as_ref())
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted)
                    .nowrap(true),
            )
            .flex_shrink(0.0),
        )),
        if view_staged {
            bind_target(
                widget(
                    Button::new("取消暂存文件")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small),
                )
                .flex_shrink(0.0)
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::GitUnstageFile(file_action_path.clone()),
                    ));
                }),
                target_ids::DIFF_DETAIL_UNSTAGE_FILE,
            )
            .into_any()
        } else {
            widget(Stack::row(0.0).gap_step(SpacingRole::Buttons).shrink(0.0))
                .children((
                    bind_target(
                        widget(
                            Button::new("暂存文件")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::GitStageFile(file_action_path.clone()),
                            ));
                        }),
                        target_ids::DIFF_DETAIL_STAGE_FILE,
                    ),
                    bind_target(
                        widget(
                            Button::new("放弃文件")
                                .kind(ButtonKind::Ghost)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::RequestConfirm(PendingConfirmAction::GitDiscardFile(
                                    file_discard_path.clone(),
                                )),
                            ));
                        }),
                        target_ids::DIFF_DETAIL_DISCARD_FILE,
                    ),
                ))
                .into_any()
        },
    ))
}

fn build_untracked_file_detail(
    store: Store<WorkbenchStore>,
    file_path: &str,
    is_split: bool,
) -> impl IntoView {
    let tools = store.tools();
    let target_path = file_path.to_owned();
    let fallback_load_path = file_path.to_owned();
    let header = build_diff_detail_header(file_path, false, Arc::from("未跟踪文件"));

    let body = dynamic(
        move || {
            let loaded = tools.git().untracked_preview_path().get() == target_path;
            (
                loaded,
                tools.git().untracked_preview_binary().get(),
                tools.git().untracked_preview_truncated().get(),
                if loaded {
                    tools.git().untracked_preview_lines().get()
                } else {
                    Vec::new()
                },
            )
        },
        move |(loaded, is_binary, truncated, lines)| {
            if !*loaded {
                let load_path = fallback_load_path.clone();
                return empty_state("未跟踪的新增文件")
                    .message(Some(Arc::from(
                        "该文件尚未纳入 Git 跟踪。可加载文本预览、点击“暂存文件”纳入暂存区，或点击上方路径在编辑器中打开。",
                    )))
                    .compact(true)
                    .action(
                        widget(
                            Button::new("加载文件内容预览")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            if !load_path.is_empty() {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::LoadUntrackedDiffPreview(load_path.clone()),
                                ));
                            }
                        }),
                    )
                    .into_any();
            }
            if *is_binary {
                return empty_state("二进制文件不支持文本预览")
                    .message(Some(Arc::from("可点击“暂存文件”直接将其纳入暂存区。")))
                    .compact(true)
                    .into_any();
            }
            if lines.is_empty() {
                return empty_state("空文件")
                    .message(Some(Arc::from("该未跟踪文件当前内容为空。")))
                    .compact(true)
                    .into_any();
            }
            let diff_lines: Vec<DiffLine> = lines
                .iter()
                .enumerate()
                .map(|(idx, line)| DiffLine::added((idx + 1) as u32, line.as_str()))
                .collect();
            let hunk_header = format!("@@ -0,0 +1,{} @@ 新增文件预览", diff_lines.len());
            let hunks: Arc<[DiffHunk]> = Arc::from(vec![DiffHunk::new(hunk_header, diff_lines)]);
            let layout = if is_split {
                DiffLayout::Split
            } else {
                DiffLayout::Unified
            };
            let mut diff_view = DiffView::new(hunks)
                .review_actions(DiffReviewActions::None)
                .layout(layout);
            {
                let style_layout = diff_view.style.layout_mut();
                style_layout.flex_grow = Some(1.0);
                style_layout.flex_shrink = Some(1.0);
            }
            let diff_widget = widget(diff_view).on_cx(move |_, event: &DiffEvent, cx| {
                if let DiffEvent::LayoutChanged { layout } = event {
                    let want_split = *layout == DiffLayout::Split;
                    if store.shell().diff_split_layout().get_untracked() != want_split {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::ToggleDiffLayout,
                        ));
                    }
                }
            });
            widget(
                Stack::fill_column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                (*truncated).then(|| {
                    callout(
                        tabler::ALERT_TRIANGLE,
                        StatusTone::Warning,
                        "未跟踪文件内容较长，已截断预览前 200 行",
                    )
                    .quiet()
                }),
                diff_widget,
            ))
            .into_any()
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((header, body))
}

pub(super) fn build_diff_file_detail(
    store: Store<WorkbenchStore>,
    file: &DiffFileRow,
    is_split: bool,
    view_staged: bool,
) -> impl IntoView {
    let badge_text: Arc<str> = if file.is_binary {
        Arc::from("二进制文件")
    } else {
        Arc::from(format!("{} 处变更", file.hunk_count))
    };

    let header = build_diff_detail_header(&file.path, view_staged, badge_text);

    let detail = if file.is_binary {
        empty_state("二进制文件不支持行级差异预览")
            .compact(true)
            .into_any()
    } else if file.hunks.is_empty() {
        empty_state("该文件暂无行级差异内容")
            .compact(true)
            .into_any()
    } else {
        let mapped_hunks = map_diff_hunks(&file.hunks);
        let layout = if is_split {
            DiffLayout::Split
        } else {
            DiffLayout::Unified
        };
        let mut diff_view = if view_staged {
            DiffView::new(mapped_hunks)
                .review_actions(DiffReviewActions::HunkOnly)
                .allow_accept(false)
                .reject_label("取消暂存块")
                .layout(layout)
        } else {
            DiffView::new(mapped_hunks)
                .review_actions(DiffReviewActions::HunkOnly)
                .accept_label("暂存块")
                .reject_label("还原块")
                .layout(layout)
        };
        {
            let style_layout = diff_view.style.layout_mut();
            style_layout.flex_grow = Some(1.0);
            style_layout.flex_shrink = Some(1.0);
        }
        let diff_file_path = file.path.clone();
        bind_target(
            widget(diff_view).on_cx(move |_, event: &DiffEvent, cx| match event {
                DiffEvent::LayoutChanged { layout } => {
                    let want_split = *layout == DiffLayout::Split;
                    if store.shell().diff_split_layout().get_untracked() != want_split {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::ToggleDiffLayout,
                        ));
                    }
                }
                DiffEvent::HunkAccepted { hunk } => {
                    if !view_staged {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::GitStageHunk {
                                path: diff_file_path.clone(),
                                hunk_index: *hunk,
                            },
                        ));
                    }
                }
                DiffEvent::HunkRejected { hunk } => {
                    if view_staged {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::GitUnstageHunk {
                                path: diff_file_path.clone(),
                                hunk_index: *hunk,
                            },
                        ));
                    } else {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::RequestConfirm(PendingConfirmAction::GitRevertHunk {
                                path: diff_file_path.clone(),
                                hunk_index: *hunk,
                            }),
                        ));
                    }
                }
                DiffEvent::LineAccepted { .. } | DiffEvent::LineRejected { .. } => {}
            }),
            target_ids::DIFF_VIEW,
        )
        .into_any()
    };

    widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((header, detail))
}

pub(crate) fn map_diff_hunks(hunks: &[DiffHunkRow]) -> Arc<[DiffHunk]> {
    let mapped: Vec<DiffHunk> = hunks
        .iter()
        .map(|hunk| {
            let (mut old_line, mut new_line) = parse_hunk_start(&hunk.header);
            let lines: Vec<DiffLine> = hunk
                .lines
                .iter()
                .map(|line| match line.kind.as_str() {
                    "added" => {
                        let out = DiffLine::added(new_line, line.text.as_str());
                        new_line = new_line.saturating_add(1);
                        out
                    }
                    "removed" => {
                        let out = DiffLine::removed(old_line, line.text.as_str());
                        old_line = old_line.saturating_add(1);
                        out
                    }
                    _ => {
                        let out = DiffLine::context(old_line, new_line, line.text.as_str());
                        old_line = old_line.saturating_add(1);
                        new_line = new_line.saturating_add(1);
                        out
                    }
                })
                .collect();
            DiffHunk::new(hunk.header.as_str(), lines)
        })
        .collect();
    Arc::from(mapped)
}

fn parse_hunk_start(header: &str) -> (u32, u32) {
    let body = header
        .strip_prefix("@@")
        .and_then(|rest| rest.split("@@").next())
        .unwrap_or("");
    let mut old_start = 1_u32;
    let mut new_start = 1_u32;
    for token in body.split_whitespace() {
        if let Some(rest) = token.strip_prefix('-') {
            if let Some(num) = parse_leading_line_number(rest) {
                old_start = num.max(1);
            }
        } else if let Some(rest) = token.strip_prefix('+')
            && let Some(num) = parse_leading_line_number(rest)
        {
            new_start = num.max(1);
        }
    }
    (old_start, new_start)
}

fn parse_leading_line_number(segment: &str) -> Option<u32> {
    let digits = segment.split(',').next()?;
    digits.parse::<u32>().ok()
}
