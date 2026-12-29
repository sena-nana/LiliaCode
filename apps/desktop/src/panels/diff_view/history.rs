use super::*;

pub(super) fn build_git_log_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("近期提交记录")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text)
                .nowrap(true),
        )
        .flex_shrink(0.0),
        widget(Stack::spacer()),
        widget(
            Button::new("刷新")
                .kind(ButtonKind::Ghost)
                .size(ControlSize::Small)
                .icon(tabler::REFRESH),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                CodingMsg::GitRefreshLog,
            ));
        }),
    ));

    let list_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(PANEL_INSET_X, SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || !tools.git().git_is_repo().get(),
            || {
                empty_state("当前工作区未初始化 Git 仓库")
                    .compact(true)
                    .into_any()
            },
        ),
        when(
            move || tools.git().git_is_repo().get() && tools.git().git_log_entries().is_empty(),
            || {
                empty_state("暂无提交记录")
                    .message(Some(Arc::from("点击右上角刷新以加载近期提交历史。")))
                    .compact(true)
                    .into_any()
            },
        ),
        when(
            move || !tools.git().git_commit_preview_hash().get().is_empty(),
            move || {
                let card = surface_item_card(SpacingStep::Md);
                widget(card).children(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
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
                                Text::new("")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Accent)
                                    .truncating(),
                            )
                            .value(move || {
                                let hash = tools.git().git_commit_preview_hash().get();
                                let short: String = hash.chars().take(8).collect();
                                if tools.git().git_commit_preview_truncated().get() {
                                    format!("提交详情 · {short}（已截断）")
                                } else {
                                    format!("提交详情 · {short}")
                                }
                            }),
                            widget(Stack::spacer()),
                            widget(
                                IconButton::tool(tabler::X, "关闭提交详情").kind(ButtonKind::Text),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::ClearGitCommitPreview,
                                ));
                            }),
                        )),
                        widget(ScrollView::fill(ScrollAxes::Vertical).label("提交详情内容"))
                            .children(
                                widget(
                                    Text::new("")
                                        .role(TypeRole::Meta)
                                        .color(SemanticColorRole::Text),
                                )
                                .value(move || tools.git().git_commit_preview_text().get()),
                            ),
                    )),
                )
            },
        ),
        tools
            .git()
            .git_log_entries()
            .keyed(|entry| entry.hash.clone())
            .each(|entry| {
                let commit_hash = entry.hash().get_untracked();
                widget(surface_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || Arc::<str>::from(entry.short_hash().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        widget(
                            Text::new("")
                                .weight(TextWeight::Medium)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || entry.subject().get()),
                        widget(Stack::spacer()),
                        widget(
                            Button::new("详情")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::InspectGitCommit(commit_hash.clone()),
                            ));
                        }),
                    )),
                    widget(
                        Text::new("")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted)
                            .truncating(),
                    )
                    .min_width(LengthSpec::Px(0.0))
                    .value(move || {
                        format!(
                            "{} · {}",
                            entry.author_name().get(),
                            entry.timestamp().get()
                        )
                    }),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        header,
        divider(),
        widget(ScrollView::fill(ScrollAxes::Vertical).label("提交记录列表")).children(list_body),
    ))
}

pub(super) fn build_git_stashes_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let header = widget(
        Stack::bar(0.0)
            .wrap(true)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("暂存列表")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text)
                .nowrap(true),
        )
        .flex_shrink(0.0),
        widget(trailing_controls()).children((
            widget(
                Button::new("暂存当前更改")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small)
                    .icon(tabler::ARCHIVE),
            )
            .disabled(move || !tools.git().git_is_repo().get())
            .disabled_reason(move || {
                reason_when(!tools.git().git_is_repo().get(), NOT_A_REPOSITORY)
            })
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    CodingMsg::GitStashPush(None),
                ));
            }),
            widget(
                Button::new("刷新")
                    .kind(ButtonKind::Ghost)
                    .size(ControlSize::Small)
                    .icon(tabler::REFRESH),
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    CodingMsg::GitRefreshStashes,
                ));
            }),
        )),
    ));

    let list_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(PANEL_INSET_X, SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || tools.git().git_stashes().is_empty(),
            || {
                empty_state("暂无暂存条目")
                    .message(Some(Arc::from(
                        "可通过“暂存当前更改”保存未提交的工作区改动。",
                    )))
                    .compact(true)
                    .into_any()
            },
        ),
        tools
            .git()
            .git_stashes()
            .keyed(|entry| format!("{}:{}", entry.index, entry.reference))
            .each(|entry| {
                let stash_idx = entry.index().get_untracked();
                let preview_idx = stash_idx;
                let apply_idx = stash_idx;
                let drop_idx = stash_idx;
                let preview_tid = format!("{}{stash_idx}", target_ids::DIFF_STASH_PREVIEW_PREFIX);
                let apply_tid = format!("{}{stash_idx}", target_ids::DIFF_STASH_APPLY_PREFIX);
                let drop_tid = format!("{}{stash_idx}", target_ids::DIFF_STASH_DROP_PREFIX);
                widget(surface_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .wrap(true)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || Arc::<str>::from(entry.reference().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        when(
                            move || !entry.branch().get().is_empty(),
                            move || {
                                status_badge(move || Arc::<str>::from(entry.branch().get()))
                                    .tone(StatusTone::Neutral)
                                    .compact(true)
                            },
                        ),
                        widget(trailing_controls()).children((
                            bind_target_dynamic(
                                widget(
                                    Button::new("预览")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::GitStashShow(Some(preview_idx)),
                                        ));
                                    },
                                ),
                                preview_tid,
                            ),
                            bind_target_dynamic(
                                widget(
                                    Button::new("应用")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::GitStashApply(Some(apply_idx)),
                                        ));
                                    },
                                ),
                                apply_tid,
                            ),
                            widget(
                                Button::new("弹出恢复")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(PendingConfirmAction::GitStashPop(
                                        Some(stash_idx),
                                    )),
                                ));
                            }),
                            bind_target_dynamic(
                                widget(
                                    Button::new("丢弃")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::RequestGitInlineConfirm {
                                                kind: String::from("drop_stash"),
                                                target: drop_idx.to_string(),
                                            },
                                        ));
                                    },
                                ),
                                drop_tid,
                            ),
                        )),
                    )),
                    widget(Text::new("").color(SemanticColorRole::Text).truncating())
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || entry.message().get()),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )),
        when(
            move || !tools.git().git_stash_preview_ref().get().is_empty(),
            move || {
                let preview_ref = tools.git().git_stash_preview_ref().get();
                let preview_files = tools.git().git_stash_preview_files().get();
                let preview_truncated = tools.git().git_stash_preview_truncated().get();
                let is_split = store.shell().diff_split_layout().get();
                let layout = if is_split {
                    DiffLayout::Split
                } else {
                    DiffLayout::Unified
                };
                widget(surface_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center),
                    )
                    .children((
                        widget(
                            Text::new(format!("暂存差异预览 · {preview_ref}"))
                                .role(TypeRole::Hint)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                        preview_truncated.then(|| {
                            status_badge("已截断")
                                .tone(StatusTone::Warning)
                                .compact(true)
                        }),
                    )),
                    if preview_files.is_empty() {
                        empty_state("该暂存条目无文本差异").compact(true).into_any()
                    } else {
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Sm)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children(
                            preview_files
                                .into_iter()
                                .map(|file| {
                                    let hunks = map_diff_hunks(&file.hunks);
                                    widget(Stack::column(0.0).gap_step(SpacingStep::Xxs)).children(
                                        (
                                            widget(PathText::new(display_path(&file.path, false))),
                                            widget(
                                                DiffView::new(hunks)
                                                    .review_actions(DiffReviewActions::None)
                                                    .layout(layout),
                                            ),
                                        ),
                                    )
                                })
                                .collect::<Vec<_>>(),
                        )
                        .into_any()
                    },
                ))
            },
        ),
    ));

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        header,
        divider(),
        widget(ScrollView::fill(ScrollAxes::Vertical).label("暂存条目列表")).children(list_body),
    ))
}
