use super::*;

pub(super) fn build_diff_files_list(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(PANEL_INSET_X, SpacingStep::Xs)
            .align(AlignSpec::Center)
            .wrap(true)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("变更文件")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        )
        .flex_shrink(0.0),
        widget(Stack::spacer()),
        when(
            move || !shell.activity_focus_id().get().is_empty(),
            || {
                bind_target(
                    widget(
                        Button::new("全部")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::OpenActivityDetail {
                                tab: WorkbenchTab::Diff,
                                focus_id: None,
                            },
                        ));
                    }),
                    target_ids::DIFF_FOCUS_CLEAR,
                )
            },
        ),
        when(
            move || {
                tools
                    .git()
                    .git_entries()
                    .get()
                    .iter()
                    .any(|e| e.bucket != "Staged")
            },
            || {
                bind_target(
                    widget(
                        Button::new("全部暂存")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::GitStageAll,
                        ));
                    }),
                    target_ids::DIFF_STAGE_ALL,
                )
            },
        ),
        when(
            move || {
                tools
                    .git()
                    .git_entries()
                    .get()
                    .iter()
                    .any(|e| e.bucket == "Staged")
            },
            || {
                bind_target(
                    widget(
                        Button::new("全部取消暂存")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::GitUnstageAll,
                        ));
                    }),
                    target_ids::DIFF_UNSTAGE_ALL,
                )
            },
        ),
    ));

    let conflicts_section = when(
        move || !tools.git().git_conflicts().is_empty(),
        move || {
            let card = surface_item_card(SpacingStep::Md).border(SemanticColorRole::Danger);
            widget(card).children(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .width(LengthSpec::Fill),
                )
                .children((
                    widget(
                        Stack::bar(0.0)
                            .wrap(true)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center),
                    )
                    .children((
                        widget(
                            Text::new("冲突文件")
                                .role(TypeRole::Hint)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Danger)
                                .nowrap(true),
                        )
                        .flex_shrink(0.0),
                        status_badge(move || {
                            Arc::<str>::from(format!("{} 处", tools.git().git_conflicts().len()))
                        })
                        .tone(StatusTone::Danger)
                        .compact(true),
                        widget(Stack::spacer()),
                        bind_target(
                            widget(
                                Button::new("中止合并")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::RequestGitInlineConfirm {
                                        kind: String::from("merge_abort"),
                                        target: String::new(),
                                    },
                                ));
                            }),
                            target_ids::DIFF_MERGE_ABORT,
                        ),
                    )),
                    tools
                        .git()
                        .git_conflicts()
                        .keyed(|c| format!("{}:{}", c.status, c.path))
                        .each(move |c| {
                            let c_path = c.path().get_untracked();
                            let open_path = c_path.clone();
                            let ours_path = c_path.clone();
                            let theirs_path = c_path.clone();
                            let ours_tid =
                                format!("{}{}", target_ids::DIFF_CONFLICT_OURS_PREFIX, c_path);
                            let theirs_tid =
                                format!("{}{}", target_ids::DIFF_CONFLICT_THEIRS_PREFIX, c_path);
                            let resolve = widget(
                                Stack::row(0.0)
                                    .wrap(true)
                                    .gap_step(SpacingStep::Xs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                bind_target_dynamic(
                                    widget(
                                        Button::new("保留当前分支内容")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::GitResolveConflict {
                                                    path: ours_path.clone(),
                                                    ours: true,
                                                },
                                            ));
                                        },
                                    ),
                                    ours_tid,
                                ),
                                bind_target_dynamic(
                                    widget(
                                        Button::new("采用传入分支内容")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::GitResolveConflict {
                                                    path: theirs_path.clone(),
                                                    ours: false,
                                                },
                                            ));
                                        },
                                    ),
                                    theirs_tid,
                                ),
                            ));
                            let mut item = ListItem::new(display_path(&c_path, false))
                                .role(ListItemRole::Button)
                                .size(ControlSize::Small)
                                .with_tooltip(display_path(&c_path, false));
                            item.style.layout_mut().min_width = Some(LengthSpec::Px(0.0));
                            let mut path_style = NodeStyle::default();
                            path_style.layout_mut().pointer_events = Some(PointerEventsSpec::None);
                            let open = widget(item)
                                .leading(
                                    status_badge(move || Arc::<str>::from(c.status().get()))
                                        .tone(StatusTone::Danger)
                                        .compact(true),
                                )
                                .content(
                                    widget(
                                        PathText::new(display_path(&c_path, false))
                                            .style(path_style),
                                    )
                                    .flex_shrink(1.0)
                                    .min_width(LengthSpec::Px(0.0)),
                                )
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        ShellMsg::OpenActivityDetail {
                                            tab: WorkbenchTab::Files,
                                            focus_id: None,
                                        },
                                    ));
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::SelectWorkspaceFile(open_path.clone()),
                                    ));
                                });
                            widget(
                                Stack::column(0.0)
                                    .gap_step(SpacingStep::Xxs)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((open, resolve))
                        })
                        .container(widget(Stack::column(0.0).gap_step(SpacingStep::Xxs))),
                )),
            )
        },
    );

    let list_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        conflicts_section,
        when(
            move || tools.git().git_entries().is_empty() && tools.git().git_conflicts().is_empty(),
            move || {
                empty_state(move || {
                    if tools.git().git_is_repo().get() {
                        Arc::<str>::from("工作区无改动")
                    } else {
                        Arc::<str>::from("暂无状态记录")
                    }
                })
                .message(move || Some(Arc::<str>::from(tools.git().git_status_summary().get())))
                .compact(true)
            },
        ),
        tools
            .git()
            .git_entries()
            .keyed(|entry| entry.id.clone())
            .each(move |entry| {
                let entry_id = entry.id().get_untracked();
                let path = entry.path().get_untracked();
                let bucket = entry.bucket().get_untracked();
                let focus_path = path.clone();
                let active_path = path.clone();
                let stage_path = path.clone();
                let unstage_path = path.clone();
                let discard_path = path.clone();
                let is_staged = bucket == "Staged";
                let is_untracked = bucket == "Untracked";

                let status_mark = widget(
                    Text::new(match bucket.as_str() {
                        "Staged" => "S",
                        "Unstaged" => "M",
                        "Untracked" => "?",
                        _ => "·",
                    })
                    .role(TypeRole::Hint)
                    .weight(TextWeight::Semibold)
                    .color(match bucket.as_str() {
                        "Staged" => SemanticColorRole::Success,
                        "Unstaged" => SemanticColorRole::Warning,
                        _ => SemanticColorRole::Muted,
                    })
                    .nowrap(true),
                )
                .flex_shrink(0.0);

                let action_menu = if is_staged {
                    bind_target(
                        widget(
                            ActionMenu::new()
                                .trigger_icon(tabler::DOTS, "文件操作")
                                .bare_trigger(true)
                                .compact_trigger(true)
                                .placement(PopoverPlacement::Left),
                        )
                        .children(bind_target(
                            widget(ActionMenuItem::new("取消暂存").leading(tabler::ARROW_BACK_UP))
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::GitUnstageFile(unstage_path.clone()),
                                    ));
                                }),
                            target_ids::diff_file_unstage_target_id(&entry_id),
                        )),
                        target_ids::diff_file_menu_target_id(&entry_id),
                    )
                    .into_any()
                } else {
                    bind_target(
                        widget(
                            ActionMenu::new()
                                .trigger_icon(tabler::DOTS, "文件操作")
                                .bare_trigger(true)
                                .compact_trigger(true)
                                .placement(PopoverPlacement::Left),
                        )
                        .children((
                            bind_target(
                                widget(ActionMenuItem::new("暂存").leading(tabler::PLUS)).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                CodingMsg::GitStageFile(stage_path.clone()),
                                            ),
                                        );
                                    },
                                ),
                                target_ids::diff_file_stage_target_id(&entry_id),
                            ),
                            bind_target(
                                widget(ActionMenuItem::new("放弃更改").leading(tabler::TRASH))
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ShellMsg::RequestConfirm(
                                                    PendingConfirmAction::GitDiscardFile(
                                                        discard_path.clone(),
                                                    ),
                                                ),
                                            ),
                                        );
                                    }),
                                target_ids::diff_file_discard_target_id(&entry_id),
                            ),
                        )),
                        target_ids::diff_file_menu_target_id(&entry_id),
                    )
                    .into_any()
                };

                let display = display_path(&path, false);
                let mut path_style = NodeStyle::default();
                path_style.layout_mut().pointer_events = Some(PointerEventsSpec::None);
                let path_view = widget(PathText::new(display.clone()).style(path_style))
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0));

                bind_target(
                    widget(
                        ListItem::new(display.clone())
                            .size(ControlSize::Small)
                            .with_tooltip(display),
                    )
                    .leading(status_mark)
                    .content(path_view)
                    .trailing(action_menu)
                    .bind(move |item| {
                        item.selected = shell.activity_focus_id().get() == active_path
                            && (is_staged == tools.git().diff_view_staged().get());
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        if tools.git().diff_view_staged().get_untracked() != is_staged {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::SetDiffViewStaged(is_staged),
                            ));
                        }
                        if is_untracked {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::LoadUntrackedDiffPreview(focus_path.clone()),
                            ));
                        }
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::OpenActivityDetail {
                                tab: WorkbenchTab::Diff,
                                focus_id: Some(focus_path.clone()),
                            },
                        ));
                    }),
                    target_ids::diff_file_target_id(&entry_id),
                )
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let list_scroll =
        widget(ScrollView::fill(ScrollAxes::Vertical).label("变更文件列表")).children(list_body);

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((header, divider(), list_scroll))
}
