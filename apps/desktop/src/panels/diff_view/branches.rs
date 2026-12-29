use super::*;

const FIELD_MIN_WIDTH_PX: f32 = 120.0;

pub(super) fn build_git_worktrees_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let add_form = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
            .surface(SemanticColorRole::Subtle)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Text::new("Git 工作树")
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
                    CodingMsg::GitRefreshWorktrees,
                ));
            }),
        )),
        widget(
            Stack::bar(0.0)
                .wrap(true)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center)
                .justify(JustifySpec::End)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Stack::row(0.0)
                    .width(LengthSpec::Px(0.0))
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(FIELD_MIN_WIDTH_PX))
                    .with_layout(|layout| {
                        layout.allow_shrink = true;
                    }),
            )
            .children(bind_target(
                text_input()
                    .label("工作树路径")
                    .placeholder("相对或子目录路径（如 .worktrees/feat）")
                    .model(tools.git().draft_worktree_path()),
                target_ids::DIFF_WORKTREE_PATH_INPUT,
            )),
            widget(
                Stack::row(0.0)
                    .width(LengthSpec::Px(0.0))
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(FIELD_MIN_WIDTH_PX))
                    .with_layout(|layout| {
                        layout.allow_shrink = true;
                    }),
            )
            .children(bind_target(
                text_input()
                    .label("分支名（可选）")
                    .placeholder("新分支或已有分支（留空则分离）")
                    .model(tools.git().draft_worktree_branch()),
                target_ids::DIFF_WORKTREE_BRANCH_INPUT,
            )),
            bind_target(
                widget(
                    Button::new("新增")
                        .kind(ButtonKind::Primary)
                        .size(ControlSize::Small),
                )
                .flex_shrink(0.0)
                .disabled(move || {
                    !tools.git().git_is_repo().get()
                        || tools.git().draft_worktree_path().get().trim().is_empty()
                })
                .disabled_reason(move || {
                    reason_when(!tools.git().git_is_repo().get(), NOT_A_REPOSITORY)
                })
                .on_cx(move |_, _: &Activate, cx| {
                    let path = tools.git().draft_worktree_path().get_untracked();
                    let branch = tools.git().draft_worktree_branch().get_untracked();
                    let branch_opt = (!branch.trim().is_empty()).then_some(branch);
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::GitWorktreeAdd {
                            path,
                            branch: branch_opt,
                        },
                    ));
                }),
                target_ids::DIFF_WORKTREE_ADD,
            ),
        )),
        widget(
            Stack::bar(0.0)
                .wrap(true)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            dynamic(
                move || tools.git().git_branches().get(),
                move |branches| {
                    if branches.is_empty() {
                        return ().into_any();
                    }
                    let opts: Vec<SelectOption> = branches
                        .iter()
                        .map(|b| SelectOption::new(b.clone(), b.clone()))
                        .collect();
                    let cur = tools.git().draft_worktree_branch().get();
                    let selected = (!cur.is_empty()).then(|| Arc::from(cur.as_str()));
                    widget(
                        Select::new(selected)
                            .label("选择已有分支")
                            .placeholder("选择已有分支填充")
                            .size(ControlSize::Small)
                            .fit_options(true)
                            .options(opts),
                    )
                    .on_cx(move |_, ev: &SelectChanged, _| {
                        tools
                            .git()
                            .draft_worktree_branch()
                            .set(ev.value.to_string());
                    })
                    .into_any()
                },
            ),
            bind_target(
                widget(Checkbox::new("移除时强制清理未提交改动", false))
                    .checked(move || tools.git().git_worktree_force_remove().get())
                    .on_cx(|_, _: &ToggleChanged, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ToggleGitWorktreeForceRemove,
                        ));
                    }),
                target_ids::DIFF_WORKTREE_FORCE_TOGGLE,
            ),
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
            move || tools.git().git_worktrees().is_empty(),
            || {
                empty_state("暂无工作树记录")
                    .message(Some(Arc::from("点击刷新或填写上方路径创建隔离工作树。")))
                    .compact(true)
                    .into_any()
            },
        ),
        tools
            .git()
            .git_worktrees()
            .keyed(|wt| wt.path.clone())
            .each(|wt| {
                let wt_path = wt.path().get_untracked();
                let open_path = wt_path.clone();
                let remove_path = wt_path.clone();
                let open_target_id =
                    format!("{}{}", target_ids::DIFF_WORKTREE_OPEN_PREFIX, wt_path);
                let remove_target_id =
                    format!("{}{}", target_ids::DIFF_WORKTREE_REMOVE_PREFIX, wt_path);
                let is_bare = wt.is_bare().get_untracked();
                let is_main = wt.is_main().get_untracked();
                widget(surface_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .wrap(true)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || {
                            let branch = wt.branch().get();
                            if !branch.is_empty() {
                                Arc::<str>::from(branch)
                            } else if wt.is_detached().get() {
                                Arc::<str>::from("游离 HEAD")
                            } else if wt.is_bare().get() {
                                Arc::<str>::from("裸仓库")
                            } else {
                                Arc::<str>::from("工作树")
                            }
                        })
                        .tone(StatusTone::Info)
                        .compact(true),
                        when(
                            move || !wt.head().get().is_empty(),
                            move || {
                                status_badge(move || {
                                    let head: String = wt.head().get().chars().take(8).collect();
                                    Arc::<str>::from(head)
                                })
                                .tone(StatusTone::Neutral)
                                .compact(true)
                            },
                        ),
                        widget(trailing_controls()).children((
                            (!is_bare).then(|| {
                                bind_target_dynamic(
                                    widget(
                                        Button::new("切入工作区")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                ShellMsg::OpenProjectFolder(open_path.clone()),
                                            ));
                                        },
                                    ),
                                    open_target_id,
                                )
                            }),
                            (!is_bare && !is_main).then(|| {
                                bind_target_dynamic(
                                    widget(
                                        Button::new("移除")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::RequestGitInlineConfirm {
                                                    kind: String::from("remove_worktree"),
                                                    target: remove_path.clone(),
                                                },
                                            ));
                                        },
                                    ),
                                    remove_target_id,
                                )
                            }),
                        )),
                    )),
                    widget(PathText::new(display_path(&wt_path, false)))
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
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
        add_form,
        divider(),
        widget(ScrollView::fill(ScrollAxes::Vertical).label("Git 工作树列表")).children(list_body),
    ))
}

pub(super) fn build_git_branches_view(store: Store<WorkbenchStore>) -> impl IntoView {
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
            Text::new("本地与远端分支")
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
            cx.dispatch_program_all(DesktopMessage::from(CodingMsg::RefreshDiff));
        }),
    ));

    let body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .padding_step(PANEL_INSET_X, SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("本地分支")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        ),
        when(
            move || tools.git().git_branch_details().is_empty(),
            || empty_state("暂无本地分支").compact(true),
        ),
        tools
            .git()
            .git_branch_details()
            .keyed(|b| b.name.clone())
            .each(|b| {
                let b_name = b.name().get_untracked();
                let switch_name = b_name.clone();
                let del_name = b_name.clone();
                let force_del_name = b_name.clone();
                let del_tid = format!("{}{}", target_ids::DIFF_BRANCH_DELETE_PREFIX, b_name);
                let is_cur = b.is_current().get_untracked();
                widget(surface_item_card(SpacingStep::Sm)).children(
                    widget(
                        Stack::bar(0.0)
                            .wrap(true)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new(b_name.clone())
                                .role(TypeRole::Body)
                                .weight(if is_cur {
                                    TextWeight::Semibold
                                } else {
                                    TextWeight::Regular
                                })
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                        is_cur
                            .then(|| status_badge("当前").tone(StatusTone::Success).compact(true)),
                        when(
                            move || !b.upstream().get().is_empty(),
                            move || {
                                status_badge(move || {
                                    let up = b.upstream().get();
                                    let a = b.ahead().get();
                                    let bh = b.behind().get();
                                    if b.gone().get() {
                                        Arc::<str>::from(format!("{up} (已失效)"))
                                    } else if a > 0 || bh > 0 {
                                        Arc::<str>::from(format!("{up} ↑{a} ↓{bh}"))
                                    } else {
                                        Arc::<str>::from(up)
                                    }
                                })
                                .tone(move || {
                                    if b.gone().get() {
                                        StatusTone::Warning
                                    } else {
                                        StatusTone::Neutral
                                    }
                                })
                                .compact(true)
                            },
                        ),
                        widget(trailing_controls()).children((
                            (!is_cur).then(|| {
                                widget(
                                    Button::new("切换")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::GitCheckoutBranch(switch_name.clone()),
                                        ));
                                    },
                                )
                            }),
                            (!is_cur).then(|| {
                                bind_target_dynamic(
                                    widget(
                                        Button::new("删除")
                                            .kind(ButtonKind::Text)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::RequestGitInlineConfirm {
                                                    kind: String::from("delete_branch"),
                                                    target: del_name.clone(),
                                                },
                                            ));
                                        },
                                    ),
                                    del_tid,
                                )
                            }),
                            (!is_cur).then(|| {
                                widget(
                                    Button::new("强删")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::RequestGitInlineConfirm {
                                                kind: String::from("force_delete_branch"),
                                                target: force_del_name.clone(),
                                            },
                                        ));
                                    },
                                )
                            }),
                        )),
                    )),
                )
            })
            .container(widget(Stack::column(0.0).gap_step(SpacingStep::Xs))),
        divider(),
        widget(
            Text::new("远端分支")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted)
                .nowrap(true),
        ),
        when(
            move || tools.git().git_remote_branches().is_empty(),
            || empty_state("暂无远端分支索引，可先执行 Fetch").compact(true),
        ),
        tools
            .git()
            .git_remote_branches()
            .keyed(|rb| rb.name.clone())
            .each(|rb| {
                let full_name = rb.name().get_untracked();
                let checkout_name = full_name.clone();
                let commit_short: String = rb.commit().get_untracked().chars().take(8).collect();
                let tid = format!(
                    "{}{}",
                    target_ids::DIFF_REMOTE_BRANCH_CHECKOUT_PREFIX,
                    full_name
                );
                widget(surface_item_card(SpacingStep::Sm)).children(
                    widget(
                        Stack::bar(0.0)
                            .wrap(true)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || Arc::<str>::from(rb.remote().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        widget(
                            Text::new(full_name)
                                .role(TypeRole::Body)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                        (!commit_short.is_empty()).then(|| {
                            status_badge(Arc::<str>::from(commit_short))
                                .tone(StatusTone::Neutral)
                                .compact(true)
                        }),
                        widget(trailing_controls()).children(bind_target_dynamic(
                            widget(
                                Button::new("检出")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::GitCheckoutRemoteBranch(checkout_name.clone()),
                                ));
                            }),
                            tid,
                        )),
                    )),
                )
            })
            .container(widget(Stack::column(0.0).gap_step(SpacingStep::Xs))),
    ));

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        header,
        divider(),
        widget(ScrollView::fill(ScrollAxes::Vertical).label("Git 分支列表")).children(body),
    ))
}
