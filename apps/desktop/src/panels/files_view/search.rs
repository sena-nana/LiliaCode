use super::*;
use nana_ui::runtime::view::ChipElExt;

pub(super) fn build_workspace_content_search_pane(
    store: Store<WorkbenchStore>,
    query_sig: Signal<String>,
) -> impl IntoView {
    let tools = store.tools();
    let dispatcher = use_context::<DesktopDispatcher>();
    let current_store_q = tools.files().workspace_search_query().get_untracked();
    if !current_store_q.is_empty() && query_sig.get_untracked() != current_store_q {
        query_sig.set(current_store_q);
    }

    let search_bar = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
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
                Stack::fill_row(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.allow_shrink = true;
                    }),
            )
            .children(
                search_input(query_sig)
                    .node_ref(target_ids::bind_target_ref(
                        target_ids::FILES_CONTENT_SEARCH_INPUT,
                    ))
                    .placeholder("搜索工作区文件内容...")
                    .accessible_name("搜索工作区文件内容")
                    .clear_label("清空搜索")
                    .size(ControlSize::Small)
                    .on_submit(move |next| {
                        let trimmed = next.trim().to_owned();
                        if !trimmed.is_empty()
                            && let Some(ref d) = dispatcher
                        {
                            d.dispatch(
                                CodingMsg::SearchWorkspaceContent {
                                    query: trimmed,
                                    offset: 0,
                                }
                                .into(),
                            );
                        }
                    }),
            ),
            widget(
                Button::new("搜索")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small)
                    .icon(tabler::SEARCH),
            )
            .disabled(move || {
                query_sig.get().trim().is_empty() || tools.files().workspace_search_loading().get()
            })
            .on_cx(move |_, _: &Activate, cx| {
                let q = query_sig.get_untracked().trim().to_owned();
                if !q.is_empty() {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::SearchWorkspaceContent {
                            query: q,
                            offset: 0,
                        },
                    ));
                }
            }),
        )),
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            bind_target(
                widget(
                    Chip::new("Aa 区分大小写")
                        .size(ControlSize::Small)
                        .accessible_name("区分大小写"),
                )
                .selected(move || tools.files().workspace_search_case_sensitive().get())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        CodingMsg::ToggleWorkspaceSearchCaseSensitive,
                    ));
                }),
                target_ids::FILES_SEARCH_CASE_TOGGLE,
            ),
            bind_target(
                widget(
                    Chip::new(".* 正则")
                        .size(ControlSize::Small)
                        .accessible_name("使用正则表达式"),
                )
                .selected(move || tools.files().workspace_search_use_regex().get())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        CodingMsg::ToggleWorkspaceSearchUseRegex,
                    ));
                }),
                target_ids::FILES_SEARCH_REGEX_TOGGLE,
            ),
            widget(
                Stack::fill_row(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.allow_shrink = true;
                    }),
            )
            .children(bind_target(
                text_input()
                    .label("文件通配符过滤")
                    .placeholder("路径过滤（如 *.rs）")
                    .model(tools.files().workspace_search_file_glob())
                    .on_cx(move |_, _: &TextSubmitted, cx| {
                        let q = query_sig.get_untracked().trim().to_owned();
                        if !q.is_empty() {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::SearchWorkspaceContent {
                                    query: q,
                                    offset: 0,
                                },
                            ));
                        }
                    }),
                target_ids::FILES_SEARCH_GLOB_INPUT,
            )),
        )),
        when(
            move || tools.files().workspace_search_loading().get(),
            || {
                widget(
                    Text::new("正在检索工作区文件...")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .nowrap(true),
                )
            },
        ),
        when(
            move || {
                !tools
                    .files()
                    .workspace_search_error()
                    .get()
                    .trim()
                    .is_empty()
            },
            move || {
                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, move || {
                    tools.files().workspace_search_error().get()
                })
                .quiet()
            },
        ),
        when(
            move || tools.files().workspace_search_skipped_files().get() > 0,
            move || {
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .truncating(),
                )
                .min_width(LengthSpec::Px(0.0))
                .value(move || {
                    format!(
                        "已跳过 {} 个超大文件（> 256 KiB）",
                        tools.files().workspace_search_skipped_files().get()
                    )
                })
            },
        ),
    ));

    let hits_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(SpacingStep::Md, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || {
                !tools.files().workspace_search_loading().get()
                    && tools.files().workspace_search_hits().is_empty()
            },
            move || {
                let searched = !tools
                    .files()
                    .workspace_search_query()
                    .get()
                    .trim()
                    .is_empty();
                empty_state(if searched {
                    "未找到匹配内容"
                } else {
                    "输入关键词搜索文件内容"
                })
                .message(Some(Arc::from(if searched {
                    "可尝试更换关键词或缩短查询词后重新回车搜索。"
                } else {
                    "支持跨文件全文检索，点击命中项可直接打开并跳转到对应行。"
                })))
                .compact(true)
            },
        ),
        tools
            .files()
            .workspace_search_hits()
            .keyed(|hit| hit.id.clone())
            .each(move |hit| {
                let hit_id = hit.id().get_untracked();
                let hit_path = hit.path().get_untracked();
                let hit_line = hit.line().get_untracked();
                let target_id =
                    format!("{}{}", target_ids::FILES_CONTENT_SEARCH_HIT_PREFIX, hit_id);
                let title = format!("{}:{}", display_path(&hit_path, false), hit_line);
                let preview = hit.text().get_untracked();
                let context_preview = hit.context_preview().get_untracked();
                let click_path = hit_path.clone();

                bind_target(
                    widget(
                        ListItem::new(format!("{title}  {preview}"))
                            .role(ListItemRole::Button)
                            .size(ControlSize::Small)
                            .with_tooltip(format!("{title}\n{preview}")),
                    )
                    .content(
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Xxs)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new(title)
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Accent)
                                    .truncating(),
                            )
                            .min_width(LengthSpec::Px(0.0)),
                            widget(
                                Text::new(preview)
                                    .role(TypeRole::Meta)
                                    .color(SemanticColorRole::Text)
                                    .truncating(),
                            )
                            .min_width(LengthSpec::Px(0.0)),
                            (!context_preview.trim().is_empty()).then(|| {
                                widget(
                                    Text::new(context_preview)
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted)
                                        .truncating(),
                                )
                                .min_width(LengthSpec::Px(0.0))
                            }),
                        )),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::OpenWorkspaceSearchHit {
                                path: click_path.clone(),
                                line: hit_line,
                            },
                        ));
                    }),
                    target_id,
                )
            }),
    ));

    let pagination_bar = when(
        move || {
            tools.files().workspace_search_offset().get() > 0
                || tools.files().workspace_search_has_more().get()
        },
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Lg, SpacingStep::Xs)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                bind_target(
                    widget(
                        Button::new("上一页")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || {
                        tools.files().workspace_search_offset().get() == 0
                            || tools.files().workspace_search_loading().get()
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        let prev_offset = tools
                            .files()
                            .workspace_search_offset()
                            .get_untracked()
                            .saturating_sub(WORKSPACE_SEARCH_PAGE_SIZE);
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SearchWorkspaceContentPage(prev_offset),
                        ));
                    }),
                    target_ids::FILES_CONTENT_SEARCH_PREV,
                ),
                widget(Stack::spacer()),
                widget(
                    Text::new("")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted)
                        .nowrap(true),
                )
                .flex_shrink(0.0)
                .value(move || {
                    let offset = tools.files().workspace_search_offset().get();
                    let count = tools.files().workspace_search_hits().len();
                    let page = offset / WORKSPACE_SEARCH_PAGE_SIZE + 1;
                    if count == 0 {
                        format!("第 {page} 页")
                    } else {
                        format!("第 {page} 页（{}-{}）", offset + 1, offset + count)
                    }
                }),
                widget(Stack::spacer()),
                bind_target(
                    widget(
                        Button::new("下一页")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .disabled(move || {
                        !tools.files().workspace_search_has_more().get()
                            || tools.files().workspace_search_loading().get()
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        let next_offset = tools
                            .files()
                            .workspace_search_offset()
                            .get_untracked()
                            .saturating_add(WORKSPACE_SEARCH_PAGE_SIZE);
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SearchWorkspaceContentPage(next_offset),
                        ));
                    }),
                    target_ids::FILES_CONTENT_SEARCH_NEXT,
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
        search_bar,
        divider(),
        widget(ScrollView::fill(ScrollAxes::Vertical).label("工作区内容搜索结果"))
            .children(hits_body),
        pagination_bar,
    ))
}
